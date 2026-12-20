use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, oneshot};
use tokio::time::timeout;

use crate::error::{PluginError, Result};
use crate::manifest::{PluginManifest, RuntimeKind, resolve_safe_assets_dir};

/// A running plugin instance managed by the kernel.
#[async_trait]
pub trait PluginInstance: Send + Sync {
    /// A retired transport remains inspectable for reload, but is not callable.
    fn retired(&self) -> bool {
        false
    }

    /// Raw remote names; the manager owns namespacing and grants.
    async fn discover_tools(&self) -> Result<Vec<crate::CommandSpec>> {
        Ok(Vec::new())
    }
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

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

/// Multiplexed, non-blocking out-of-process JSON-RPC 2.0 plugin communicating over stdin/stdout.
///
/// Concurrent requests (such as `sandbox.cancel` while `sandbox.exec` is active)
/// do not block each other, and a timed-out call removes its ID from `pending` so late replies
/// never poison subsequent calls.
pub struct StdioRpcInstance {
    plugin_id: String,
    health_timeout: Duration,
    command_timeout: Duration,
    next_id: AtomicU64,
    stdin: Mutex<ChildStdin>,
    child: Mutex<Child>,
    pending: PendingMap,
}

impl StdioRpcInstance {
    async fn request(&self, method: &str, params: Value, req_timeout: Duration) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = RpcRequest {
            jsonrpc: "2.0",
            id,
            method,
            params,
        };
        let mut line = serde_json::to_string(&req)?;
        line.push('\n');

        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        {
            let mut stdin = self.stdin.lock().await;
            if let Err(err) = stdin.write_all(line.as_bytes()).await {
                self.pending.lock().await.remove(&id);
                return Err(err.into());
            }
            if let Err(err) = stdin.flush().await {
                self.pending.lock().await.remove(&id);
                return Err(err.into());
            }
        }

        match timeout(req_timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(PluginError::Protocol {
                plugin_id: self.plugin_id.clone(),
                message: "plugin closed stdout unexpectedly".into(),
            }),
            Err(_) => {
                // Remove timed-out ID so any late reply is safely discarded.
                self.pending.lock().await.remove(&id);
                Err(PluginError::HealthCheckFailed {
                    plugin_id: self.plugin_id.clone(),
                    reason: format!("request '{method}' timed out after {:?}", req_timeout),
                })
            }
        }
    }
}

#[async_trait]
impl PluginInstance for StdioRpcInstance {
    async fn init(&self) -> Result<()> {
        self.request("plugin.init", json!({}), self.health_timeout)
            .await
            .map(|_| ())
    }

    async fn ping(&self) -> Result<()> {
        let res = self
            .request("plugin.ping", json!({}), self.health_timeout)
            .await?;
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
            self.command_timeout,
        )
        .await
    }

    async fn shutdown(&self) -> Result<()> {
        let mut child = self.child.lock().await;
        // Best-effort graceful kill; ensures zero orphan processes on dispose.
        let _ = child.start_kill();
        let _ = timeout(Duration::from_millis(500), child.wait()).await;
        self.pending.lock().await.clear();
        Ok(())
    }
}

/// Runtime implementation for `kind = "rpc-stdio"` plugins.
#[derive(Debug, Clone)]
pub struct StdioRpcRuntime {
    pub request_timeout: Duration,
    pub command_timeout: Duration,
    /// Optional authoritative project root injected as `BRIDLE_PROJECT_ROOT`.
    pub project_root: Option<std::path::PathBuf>,
}

impl Default for StdioRpcRuntime {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(3),
            command_timeout: Duration::from_secs(1200),
            project_root: None,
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
            .env_remove("BRIDLE_SOCKET")
            .env_remove("XDG_RUNTIME_DIR")
            .current_dir(plugin_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        if let Some(ref root) = self.project_root {
            cmd.env("BRIDLE_PROJECT_ROOT", root);
        }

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

        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let reader_pending = pending.clone();
        let reader_plugin_id = manifest.plugin.id.clone();

        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line).await {
                    Ok(0) | Err(_) => {
                        // EOF / pipe error: fail all inflight waiters cleanly.
                        let mut map = reader_pending.lock().await;
                        for (_, tx) in map.drain() {
                            let _ = tx.send(Err(PluginError::Protocol {
                                plugin_id: reader_plugin_id.clone(),
                                message: "plugin closed stdout unexpectedly".into(),
                            }));
                        }
                        break;
                    }
                    Ok(_) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(resp) = serde_json::from_str::<RpcResponse>(trimmed)
                            && let Some(tx) = reader_pending.lock().await.remove(&resp.id)
                        {
                            let outcome = if let Some(err) = resp.error {
                                Err(PluginError::Protocol {
                                    plugin_id: reader_plugin_id.clone(),
                                    message: format!("RPC error {}: {}", err.code, err.message),
                                })
                            } else {
                                Ok(resp.result.unwrap_or(Value::Null))
                            };
                            let _ = tx.send(outcome);
                        }
                    }
                }
            }
        });

        Ok(Box::new(StdioRpcInstance {
            plugin_id: manifest.plugin.id.clone(),
            health_timeout: self.request_timeout,
            command_timeout: self.command_timeout,
            next_id: AtomicU64::new(1),
            stdin: Mutex::new(stdin),
            child: Mutex::new(child),
            pending,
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
        let assets_path = resolve_safe_assets_dir(
            plugin_dir,
            manifest.runtime.assets_dir.as_deref(),
        )?;
        Ok(Box::new(StaticAssetsInstance {
            plugin_id: manifest.plugin.id.clone(),
            assets_path,
        }))
    }
}
