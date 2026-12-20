use std::collections::HashSet;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

use crate::error::{PluginError, Result};
use crate::manifest::{CommandSpec, PluginManifest, RuntimeKind};
use crate::runtime::{PluginInstance, PluginRuntime};

#[derive(Debug, Serialize)]
struct McpRequest<'a> {
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<u64>,
    method: &'a str,
    params: Value,
}

#[derive(Debug, Deserialize)]
struct McpResponse {
    id: u64,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<McpErrorObj>,
}

#[derive(Debug, Deserialize)]
struct McpErrorObj {
    code: i64,
    message: String,
}

struct McpTransport {
    // Dropping the transport retires the catalog even on future cancellation.
    _lifetime: std::sync::Arc<()>,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// Bridges a standard Model Context Protocol (MCP) stdio server into Bridle's
/// `PluginInstance` trait so any MCP server gets capability gating and LIFO disposal.
pub struct McpStdioInstance {
    plugin_id: String,
    request_timeout: Duration,
    next_id: AtomicU64,
    transport: Mutex<Option<McpTransport>>,
    lifetime: std::sync::Weak<()>,
    stop: tokio::sync::Notify,
}

impl McpStdioInstance {
    fn protocol(&self, message: &str) -> PluginError {
        PluginError::Protocol {
            plugin_id: self.plugin_id.clone(),
            message: message.into(),
        }
    }

    async fn send_request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = McpRequest {
            jsonrpc: "2.0",
            id: Some(id),
            method,
            params,
        };
        let mut line = serde_json::to_string(&req)?;
        line.push('\n');

        // Only return the stream after consuming a matching response. Cancellation,
        // timeout or framing errors drop the kill-on-drop child, never reuse its tail.
        let mut slot = self.transport.lock().await;
        let mut guard = slot
            .take()
            .ok_or_else(|| self.protocol("MCP stream closed; reload required"))?;
        let fut = async {
            guard.stdin.write_all(line.as_bytes()).await?;
            guard.stdin.flush().await?;

            // Notifications may precede a response. Bound the entire exchange,
            // not just each line, so notifications cannot reset the budget.
            let mut reader = (&mut guard.stdout).take(1024 * 1024);
            let resp: McpResponse = loop {
                let mut line = String::new();
                if reader.read_line(&mut line).await? == 0 {
                    return Err(self.protocol("MCP stdout closed or response budget exhausted"));
                }
                if !line.ends_with('\n') {
                    return Err(self.protocol("truncated or oversized MCP response"));
                }
                let frame: Value = serde_json::from_str(&line)?;
                if frame["jsonrpc"] != "2.0" {
                    return Err(self.protocol("invalid JSON-RPC version"));
                }
                if frame["method"].is_string()
                    && frame.get("result").is_none()
                    && frame.get("error").is_none()
                {
                    if let Some(peer_id) = frame.get("id") {
                        let mut reply = json!({"jsonrpc":"2.0","id":peer_id});
                        if frame["method"] == "ping" {
                            reply["result"] = json!({});
                        } else {
                            reply["error"] = json!({"code":-32601,"message":"Method not found"});
                        }
                        guard
                            .stdin
                            .write_all(format!("{reply}\n").as_bytes())
                            .await?;
                        guard.stdin.flush().await?;
                    }
                    continue;
                }
                if frame.get("method").is_some()
                    || frame.get("result").is_some() == frame.get("error").is_some()
                {
                    return Err(self.protocol("invalid MCP response envelope"));
                }
                break serde_json::from_value(frame)?;
            };
            if resp.id != id {
                return Err(PluginError::Protocol {
                    plugin_id: self.plugin_id.clone(),
                    message: format!("mismatched MCP response id: expected {id}, got {}", resp.id),
                });
            }
            Ok(resp)
        };

        let resp = tokio::select! {
            biased;
            _ = self.stop.notified() => return Err(self.protocol("MCP shutdown during request; effects may have occurred")),
            response = timeout(self.request_timeout, fut) => response.map_err(|_| PluginError::HealthCheckFailed {
                plugin_id: self.plugin_id.clone(),
                reason: format!("MCP request '{method}' timed out"),
            })??,
        };
        *slot = Some(guard);
        if let Some(err) = resp.error {
            return Err(self.protocol(&format!("MCP error {}: {}", err.code, err.message)));
        }
        resp.result
            .ok_or_else(|| self.protocol("missing MCP result"))
    }

    async fn send_notification(&self, method: &str, params: Value) -> Result<()> {
        let req = McpRequest {
            jsonrpc: "2.0",
            id: None,
            method,
            params,
        };
        let mut line = serde_json::to_string(&req)?;
        line.push('\n');
        let mut slot = self.transport.lock().await;
        let guard = slot
            .as_mut()
            .ok_or_else(|| self.protocol("MCP stream closed"))?;
        guard.stdin.write_all(line.as_bytes()).await?;
        guard.stdin.flush().await?;
        Ok(())
    }
}

#[async_trait]
impl PluginInstance for McpStdioInstance {
    fn retired(&self) -> bool {
        self.lifetime.strong_count() == 0
    }

    async fn discover_tools(&self) -> Result<Vec<CommandSpec>> {
        let mut params = json!({});
        let mut cursors = HashSet::new();
        let mut specs = Vec::new();
        for _ in 0..32 {
            let result = self.send_request("tools/list", params).await?;
            let tools = result["tools"]
                .as_array()
                .ok_or_else(|| self.protocol("missing tools array"))?;
            for tool in tools {
                if specs.len() >= 1024 {
                    return Err(self.protocol("MCP tool limit exceeded"));
                }
                let name = tool["name"]
                    .as_str()
                    .ok_or_else(|| self.protocol("missing tool name"))?;
                specs.push(CommandSpec {
                    name: name.into(),
                    description: tool["description"]
                        .as_str()
                        .unwrap_or_default()
                        .chars()
                        .take(2048)
                        .collect(),
                    input_schema: tool.get("inputSchema").cloned(),
                    output_schema: tool.get("outputSchema").cloned(),
                    required_capabilities: Vec::new(),
                });
            }
            match result.get("nextCursor") {
                None | Some(Value::Null) => return Ok(specs),
                Some(Value::String(s)) if !s.is_empty() && cursors.insert(s.clone()) => {
                    params = json!({"cursor":s})
                }
                _ => return Err(self.protocol("invalid or repeated tools/list cursor")),
            }
        }
        Err(self.protocol("tools/list page limit exceeded"))
    }

    async fn init(&self) -> Result<()> {
        let hello = self
            .send_request(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": "bridle", "version": env!("CARGO_PKG_VERSION") }
                }),
            )
            .await?;
        if !matches!(
            hello["protocolVersion"].as_str(),
            Some("2024-11-05" | "2025-03-26" | "2025-06-18")
        ) {
            return Err(self.protocol("unsupported MCP protocol version"));
        }
        let server = hello["serverInfo"]["name"]
            .as_str()
            .ok_or_else(|| self.protocol("missing server identity"))?;
        if matches!(
            server.trim().to_ascii_lowercase().as_str(),
            "" | "bridle" | "bridleos" | "bridle-mcp-server"
        ) {
            return Err(self.protocol("missing or recursive Bridle MCP identity"));
        }
        self.send_notification("notifications/initialized", json!({}))
            .await
    }

    async fn ping(&self) -> Result<()> {
        let _ = self.send_request("ping", json!({})).await?;
        Ok(())
    }

    async fn call_command(&self, command: &str, args: Value) -> Result<Value> {
        self.send_request(
            "tools/call",
            json!({
                "name": command,
                "arguments": args,
            }),
        )
        .await
    }

    async fn shutdown(&self) -> Result<()> {
        self.stop.notify_one();
        let Some(mut guard) = self.transport.lock().await.take() else {
            return Ok(());
        };
        let _ = guard.child.start_kill();
        let _ = timeout(Duration::from_millis(500), guard.child.wait()).await;
        Ok(())
    }
}

/// Validate the complete candidate before publishing any names. Neither a
/// plugin id nor a tool name can contain the namespace delimiter.
pub(crate) async fn import_tools(
    instance: &dyn PluginInstance,
    id: &str,
    caps: &bridle_core::CapabilitySet,
) -> Result<Vec<CommandSpec>> {
    let mut tools = instance.discover_tools().await?;
    let mut seen = HashSet::new();
    for tool in &mut tools {
        let invalid = |reason: &str| PluginError::Protocol {
            plugin_id: id.into(),
            message: reason.into(),
        };
        if tool.name.is_empty()
            || tool.name.len() > 128
            || !tool
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(invalid("invalid or nested MCP tool name"));
        }
        tool.name = format!("mcp:{id}:{}", tool.name);
        if !seen.insert(tool.name.clone()) {
            return Err(PluginError::DuplicateCommand {
                command: tool.name.clone(),
                existing_plugin: id.into(),
            });
        }
        let input = tool
            .input_schema
            .as_ref()
            .ok_or_else(|| invalid("missing input schema"))?;
        for schema in std::iter::once(input).chain(tool.output_schema.as_ref()) {
            if schema["type"] != "object" {
                return Err(invalid("MCP schema must describe an object"));
            }
            crate::validate_schema_definition(schema).map_err(|e| invalid(&e.join("; ")))?;
        }
        tool.required_capabilities = caps.iter().cloned().collect();
    }
    Ok(tools)
}

/// Runtime adapter for `kind = "mcp-stdio"` plugins.
#[derive(Debug, Clone)]
pub struct McpStdioRuntime {
    pub request_timeout: Duration,
}

impl Default for McpStdioRuntime {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(5),
        }
    }
}

#[async_trait]
impl PluginRuntime for McpStdioRuntime {
    async fn spawn(
        &self,
        manifest: &PluginManifest,
        plugin_dir: &Path,
    ) -> Result<Box<dyn PluginInstance>> {
        if manifest.runtime.kind != RuntimeKind::McpStdio {
            return Err(PluginError::UnsupportedRuntime(format!(
                "{:?}",
                manifest.runtime.kind
            )));
        }

        let entry = &manifest.runtime.entrypoint;
        let program = if entry.starts_with("./") || entry.starts_with("../") {
            plugin_dir.join(entry)
        } else {
            Path::new(entry).to_path_buf()
        };

        let mut cmd = Command::new(&program);
        cmd.args(&manifest.runtime.args)
            .current_dir(plugin_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| PluginError::HealthCheckFailed {
            plugin_id: manifest.plugin.id.clone(),
            reason: format!("failed to spawn MCP server '{}': {e}", program.display()),
        })?;

        let stdin = child.stdin.take().ok_or_else(|| PluginError::Protocol {
            plugin_id: manifest.plugin.id.clone(),
            message: "failed to capture MCP stdin".into(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| PluginError::Protocol {
            plugin_id: manifest.plugin.id.clone(),
            message: "failed to capture MCP stdout".into(),
        })?;

        let lifetime = std::sync::Arc::new(());
        Ok(Box::new(McpStdioInstance {
            lifetime: std::sync::Arc::downgrade(&lifetime),
            plugin_id: manifest.plugin.id.clone(),
            request_timeout: self.request_timeout,
            next_id: AtomicU64::new(1),
            stop: tokio::sync::Notify::new(),
            transport: Mutex::new(Some(McpTransport {
                _lifetime: lifetime,
                child,
                stdin,
                stdout: BufReader::new(stdout),
            })),
        }))
    }
}
