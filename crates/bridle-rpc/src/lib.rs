//! `bridle-rpc`: Shared newline-delimited JSON-RPC 2.0 protocol over Unix domain sockets.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

pub type Result<T> = std::result::Result<T, RpcError>;

#[derive(Debug, Error)]
pub enum RpcError {
    #[error("I/O error (is bridled running?): {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("daemon returned error {code}: {message}")]
    Remote { code: i64, message: String },

    #[error("empty response from daemon")]
    EmptyResponse,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcRequest {
    pub jsonrpc: String,
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

impl RpcRequest {
    pub fn new(id: u64, method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            method: method.into(),
            params,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcErrorObject {
    pub code: i64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcResponse {
    pub jsonrpc: String,
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcErrorObject>,
}

impl RpcResponse {
    pub fn ok(id: u64, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: u64, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(RpcErrorObject {
                code,
                message: message.into(),
            }),
        }
    }
}

/// Default Unix domain socket path for `bridled`.
pub fn default_socket_path() -> PathBuf {
    if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR")
        && !runtime.is_empty()
    {
        return PathBuf::from(runtime).join("bridle.sock");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(".local/state/bridle/bridle.sock");
    }
    PathBuf::from("/tmp/bridle.sock")
}

/// Default global `libSQL` database path for `bridled`.
pub fn default_global_db_path() -> PathBuf {
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(".local/share/bridle/global.db");
    }
    PathBuf::from("/tmp/bridle-global.db")
}

/// Thin async client for sending a single JSON-RPC 2.0 request over a Unix socket.
pub async fn call_daemon(
    socket_path: impl AsRef<Path>,
    method: impl Into<String>,
    params: Value,
) -> Result<Value> {
    let stream = UnixStream::connect(socket_path.as_ref()).await?;
    let (reader, mut writer) = stream.into_split();

    let req = RpcRequest::new(1, method, params);
    let mut payload = serde_json::to_string(&req)?;
    payload.push('\n');
    writer.write_all(payload.as_bytes()).await?;
    writer.flush().await?;

    let mut lines = BufReader::new(reader);
    let mut line = String::new();
    let n = lines.read_line(&mut line).await?;
    if n == 0 {
        return Err(RpcError::EmptyResponse);
    }

    let resp: RpcResponse = serde_json::from_str(line.trim())?;
    if let Some(err) = resp.error {
        return Err(RpcError::Remote {
            code: err.code,
            message: err.message,
        });
    }
    Ok(resp.result.unwrap_or(Value::Null))
}
