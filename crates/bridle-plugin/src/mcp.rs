use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

use crate::error::{PluginError, Result};
use crate::manifest::{PluginManifest, RuntimeKind};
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
    transport: Mutex<McpTransport>,
}

impl McpStdioInstance {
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

        let mut guard = self.transport.lock().await;
        let fut = async {
            guard.stdin.write_all(line.as_bytes()).await?;
            guard.stdin.flush().await?;

            let mut resp_line = String::new();
            let bytes = guard.stdout.read_line(&mut resp_line).await?;
            if bytes == 0 {
                return Err(PluginError::Protocol {
                    plugin_id: self.plugin_id.clone(),
                    message: "MCP server closed stdout unexpectedly".into(),
                });
            }
            let resp: McpResponse = serde_json::from_str(resp_line.trim())?;
            if resp.id != id {
                return Err(PluginError::Protocol {
                    plugin_id: self.plugin_id.clone(),
                    message: format!("mismatched MCP response id: expected {id}, got {}", resp.id),
                });
            }
            if let Some(err) = resp.error {
                return Err(PluginError::Protocol {
                    plugin_id: self.plugin_id.clone(),
                    message: format!("MCP error {}: {}", err.code, err.message),
                });
            }
            Ok(resp.result.unwrap_or(Value::Null))
        };

        timeout(self.request_timeout, fut).await.map_err(|_| {
            PluginError::HealthCheckFailed {
                plugin_id: self.plugin_id.clone(),
                reason: format!("MCP request '{method}' timed out"),
            }
        })?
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
        let mut guard = self.transport.lock().await;
        guard.stdin.write_all(line.as_bytes()).await?;
        guard.stdin.flush().await?;
        Ok(())
    }
}

#[async_trait]
impl PluginInstance for McpStdioInstance {
    async fn init(&self) -> Result<()> {
        self.send_request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "bridle", "version": env!("CARGO_PKG_VERSION") }
            }),
        )
        .await?;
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
        let mut guard = self.transport.lock().await;
        let _ = guard.child.start_kill();
        let _ = timeout(Duration::from_millis(500), guard.child.wait()).await;
        Ok(())
    }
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

        Ok(Box::new(McpStdioInstance {
            plugin_id: manifest.plugin.id.clone(),
            request_timeout: self.request_timeout,
            next_id: AtomicU64::new(1),
            transport: Mutex::new(McpTransport {
                child,
                stdin,
                stdout: BufReader::new(stdout),
            }),
        }))
    }
}
