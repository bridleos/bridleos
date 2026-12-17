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

/// A running plugin instance managed by the kernel.
#[async_trait]
pub trait PluginInstance: Send + Sync {
    async fn init(&self) -> Result<()>;
    async fn ping(&self) -> Result<()>;
    async fn call_command(&self, command: &str, args: Value) -> Result<Value>;
    async fn shutdown(&self) -> Result<()>;
}

/// Factory that spawns plugin instances for a given `RuntimeKind`.
#[async_trait]
pub trait PluginRuntime: Send + Sync {
    async fn spawn(
        &self,
        manifest: &PluginManifest,
        plugin_dir: &Path,
    ) -> Result<Box<dyn PluginInstance>>;
}

#[derive(Debug, Serialize)]
struct RpcRequest<'a> {
    jsonrpc: &'static str,
    id: u64,
    method: &'a str,
    params: Value,
}

#[derive(Debug, Deserialize)]
struct RpcResponse {
    id: u64,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<RpcErrorObj>,
}

#[derive(Debug, Deserialize)]
struct RpcErrorObj {
    code: i64,
    message: String,
}

struct StdioTransport {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

/// Out-of-process JSON-RPC 2.0 plugin communicating over stdin/stdout.
pub struct StdioRpcInstance {
    plugin_id: String,
    request_timeout: Duration,
    next_id: AtomicU64,
    transport: Mutex<StdioTransport>,
}

impl StdioRpcInstance {
    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = RpcRequest {
            jsonrpc: "2.0",
            id,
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
                    message: "plugin closed stdout unexpectedly".into(),
                });
            }
            let resp: RpcResponse = serde_json::from_str(resp_line.trim())?;
            if resp.id != id {
                return Err(PluginError::Protocol {
                    plugin_id: self.plugin_id.clone(),
                    message: format!("mismatched response id: expected {id}, got {}", resp.id),
                });
            }
            if let Some(err) = resp.error {
                return Err(PluginError::Protocol {
                    plugin_id: self.plugin_id.clone(),
                    message: format!("RPC error {}: {}", err.code, err.message),
                });
            }
            Ok(resp.result.unwrap_or(Value::Null))
        };

        timeout(self.request_timeout, fut).await.map_err(|_| {
            PluginError::HealthCheckFailed {
                plugin_id: self.plugin_id.clone(),
                reason: format!("request '{method}' timed out after {:?}", self.request_timeout),
            }
        })?
    }
}

#[async_trait]
impl PluginInstance for StdioRpcInstance {
    async fn init(&self) -> Result<()> {
        self.request("plugin.init", json!({})).await.map(|_| ())
    }

    async fn ping(&self) -> Result<()> {
        let res = self.request("plugin.ping", json!({})).await?;
        if res == json!("pong") || res.get("ok") == Some(&json!(true)) {
            Ok(())
        } else {
            Err(PluginError::HealthCheckFailed {
                plugin_id: self.plugin_id.clone(),
                reason: format!("unexpected ping response: {res}"),
            })
        }
    }

    async fn call_command(&self, command: &str, args: Value) -> Result<Value> {
        self.request(
            "command.run",
            json!({
                "command": command,
                "args": args,
            }),
        )
        .await
    }

    async fn shutdown(&self) -> Result<()> {
        let mut guard = self.transport.lock().await;
        // Best-effort graceful kill; ensures zero orphan processes on dispose.
        let _ = guard.child.start_kill();
        let _ = timeout(Duration::from_millis(500), guard.child.wait()).await;
        Ok(())
    }
}

/// Runtime implementation for `kind = "rpc-stdio"` plugins.
#[derive(Debug, Clone)]
pub struct StdioRpcRuntime {
    pub request_timeout: Duration,
}

impl Default for StdioRpcRuntime {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(3),
        }
    }
}

#[async_trait]
impl PluginRuntime for StdioRpcRuntime {
    async fn spawn(
        &self,
        manifest: &PluginManifest,
        plugin_dir: &Path,
    ) -> Result<Box<dyn PluginInstance>> {
        if manifest.runtime.kind != RuntimeKind::RpcStdio {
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
            reason: format!("failed to spawn '{}': {e}", program.display()),
        })?;

        let stdin = child.stdin.take().ok_or_else(|| PluginError::Protocol {
            plugin_id: manifest.plugin.id.clone(),
            message: "failed to capture plugin stdin".into(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| PluginError::Protocol {
            plugin_id: manifest.plugin.id.clone(),
            message: "failed to capture plugin stdout".into(),
        })?;

        Ok(Box::new(StdioRpcInstance {
            plugin_id: manifest.plugin.id.clone(),
            request_timeout: self.request_timeout,
            next_id: AtomicU64::new(1),
            transport: Mutex::new(StdioTransport {
                child,
                stdin,
                stdout: BufReader::new(stdout),
            }),
        }))
    }
}

/// Static asset bundle instance for `kind = "static-assets"` UI plugins.
///
/// Validates that the declared `assets_dir` exists on disk and exposes no executable commands.
pub struct StaticAssetsInstance {
    plugin_id: String,
    assets_path: std::path::PathBuf,
}

impl StaticAssetsInstance {
    pub fn assets_path(&self) -> &Path {
        &self.assets_path
    }
}

#[async_trait]
impl PluginInstance for StaticAssetsInstance {
    async fn init(&self) -> Result<()> {
        if self.assets_path.is_dir() {
            Ok(())
        } else {
            Err(PluginError::HealthCheckFailed {
                plugin_id: self.plugin_id.clone(),
                reason: format!(
                    "static assets directory not found: {}",
                    self.assets_path.display()
                ),
            })
        }
    }

    async fn ping(&self) -> Result<()> {
        self.init().await
    }

    async fn call_command(&self, command: &str, _args: Value) -> Result<Value> {
        Err(PluginError::NotFound(format!(
            "static-assets plugin '{}' does not expose command '{command}'",
            self.plugin_id
        )))
    }

    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }
}

/// Runtime implementation for `kind = "static-assets"` UI plugins.
#[derive(Debug, Clone, Default)]
pub struct StaticAssetsRuntime;

#[async_trait]
impl PluginRuntime for StaticAssetsRuntime {
    async fn spawn(
        &self,
        manifest: &PluginManifest,
        plugin_dir: &Path,
    ) -> Result<Box<dyn PluginInstance>> {
        if manifest.runtime.kind != RuntimeKind::StaticAssets {
            return Err(PluginError::UnsupportedRuntime(format!(
                "{:?}",
                manifest.runtime.kind
            )));
        }
        let rel = manifest
            .runtime
            .assets_dir
            .as_deref()
            .unwrap_or("./dist");
        let assets_path = plugin_dir.join(rel);
        Ok(Box::new(StaticAssetsInstance {
            plugin_id: manifest.plugin.id.clone(),
            assets_path,
        }))
    }
}
