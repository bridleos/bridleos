//! `bridle-surface`: Local HTTP + SSE `api.service` gateway for BridleOS static webapps.
//!
//! Serves pre-built static `dist/` bundles (from `kind = "static-assets"` UI plugins),
//! proxies JSON-RPC calls (`POST /api/rpc`) to `bridled`'s Unix domain socket, and
//! streams live daemon events over Server-Sent Events (`GET /api/events?after_seq=...`).
//!
//! All `/api/*` endpoints enforce a per-session loopback bearer token and `Origin`
//! allowlist to prevent cross-site localhost attacks.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bridle_rpc::call_daemon;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tracing::{info, warn};

static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

const FALLBACK_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>BridleOS</title>
  <style>
    :root { color-scheme: dark; }
    body { margin: 0; font-family: system-ui, sans-serif; background: #0f1117; color: #e6edf3; padding: 2rem; }
    pre { background: #161b22; padding: 1rem; border-radius: 8px; overflow-x: auto; }
  </style>
</head>
<body>
  <h1>BridleOS Local Gateway</h1>
  <p>No static <code>ui_plugin</code> bundle configured. Connected to <code>bridled</code> via <code>/api/rpc</code> and <code>/api/events</code>.</p>
  <pre id="status">Loading...</pre>
  <script>
    const token = new URLSearchParams(location.search).get('token') || '';
    fetch('/api/rpc', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'Authorization': 'Bearer ' + token },
      body: JSON.stringify({ method: 'daemon.status', params: {} })
    }).then(r => r.json()).then(d => {
      document.getElementById('status').textContent = JSON.stringify(d, null, 2);
    });
  </script>
</body>
</html>
"#;

/// Configuration for starting the local `api.service` HTTP/SSE gateway.
#[derive(Debug, Clone)]
pub struct SurfaceConfig {
    pub socket_path: PathBuf,
    pub project_path: PathBuf,
    /// Pre-built static `dist/` directory (e.g. from a `static-assets` UI plugin).
    pub ui_dir: Option<PathBuf>,
    /// Loopback bind address (e.g. `"127.0.0.1:0"` or `"127.0.0.1:7878"`).
    pub bind_addr: String,
    /// Optional explicit bearer token; generated automatically if `None`.
    pub auth_token: Option<String>,
}

/// Handle to a running local `api.service` gateway.
pub struct SurfaceHandle {
    pub addr: SocketAddr,
    pub url: String,
    pub token: String,
    shutdown_tx: watch::Sender<bool>,
}

impl SurfaceHandle {
    /// Signal the gateway listener and active SSE streams to shut down cleanly.
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}

struct GatewayState {
    socket_path: PathBuf,
    project_path: String,
    ui_dir: Option<PathBuf>,
    token: String,
    port: u16,
    shutdown_rx: watch::Receiver<bool>,
}

/// Generate a per-session 32-hex-char bearer token.
pub fn generate_session_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pid = std::process::id();
    let seq = TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut hasher = Sha256::new();
    hasher.update(nanos.to_le_bytes());
    hasher.update(pid.to_le_bytes());
    hasher.update(seq.to_le_bytes());
    let digest = format!("{:x}", hasher.finalize());
    digest[..32].to_string()
}

/// Start the `api.service` HTTP/SSE gateway in the background and return a `SurfaceHandle`.
pub async fn start_surface(cfg: SurfaceConfig) -> std::io::Result<SurfaceHandle> {
    let listener = TcpListener::bind(&cfg.bind_addr).await?;
    let addr = listener.local_addr()?;
    let token = cfg.auth_token.unwrap_or_else(generate_session_token);
    let url = format!("http://{addr}/?token={token}");
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let ui_dir = cfg
        .ui_dir
        .map(|d| std::fs::canonicalize(&d).unwrap_or(d));
    let project_path = std::fs::canonicalize(&cfg.project_path)
        .unwrap_or(cfg.project_path)
        .display()
        .to_string();

    let state = Arc::new(GatewayState {
        socket_path: cfg.socket_path,
        project_path,
        ui_dir,
        token: token.clone(),
        port: addr.port(),
        shutdown_rx: shutdown_rx.clone(),
    });

    info!(url = %format!("http://{addr}"), "bridle-surface api.service listening");

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _)) => {
                            let st = state.clone();
                            tokio::spawn(async move {
                                if let Err(err) = handle_http(stream, st).await {
                                    warn!(error = %err, "surface http connection error");
                                }
                            });
                        }
                        Err(err) => {
                            warn!(error = %err, "surface accept error");
                            break;
                        }
                    }
                }
            }
        }
    });

    Ok(SurfaceHandle {
        addr,
        url,
        token,
        shutdown_tx,
    })
}

/// Backwards-compatible foreground server helper (`bridleos ui`).
pub async fn serve_surface(
    socket_path: PathBuf,
    project_path: PathBuf,
    port: u16,
) -> std::io::Result<()> {
    serve_surface_with_ui(socket_path, project_path, None, port).await
}

/// Foreground server helper with optional static UI `dist/` directory.
pub async fn serve_surface_with_ui(
    socket_path: PathBuf,
    project_path: PathBuf,
    ui_dir: Option<PathBuf>,
    port: u16,
) -> std::io::Result<()> {
    let handle = start_surface(SurfaceConfig {
        socket_path,
        project_path,
        ui_dir,
        bind_addr: format!("127.0.0.1:{port}"),
        auth_token: None,
    })
    .await?;
    println!("BridleOS api.service listening at {}", handle.url);
    let _ = tokio::signal::ctrl_c().await;
    handle.shutdown();
    Ok(())
}

async fn handle_http(mut stream: TcpStream, state: Arc<GatewayState>) -> std::io::Result<()> {
    let (reader_half, mut writer_half) = stream.split();
    let mut reader = BufReader::new(reader_half);

    let mut request_line = String::new();
    if reader.read_line(&mut request_line).await? == 0 {
        return Ok(());
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let target = parts.next().unwrap_or("/");

    let mut content_len = 0usize;
    let mut headers: HashMap<String, String> = HashMap::new();
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).await?;
        let trimmed = header.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if key == "content-length" {
                content_len = val.parse().unwrap_or(0);
            }
            headers.insert(key, val);
        }
    }

    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body).await?;
    }

    let (path_only, query_str) = target.split_once('?').unwrap_or((target, ""));
    let query = parse_query(query_str);

    // Enforce Origin allowlist + bearer token on all `/api/*` endpoints.
    if path_only.starts_with("/api/") {
        if let Some(origin) = headers.get("origin")
            && !is_allowed_origin(origin, state.port)
        {
            return write_response(
                &mut writer_half,
                "403 Forbidden",
                "application/json",
                br#"{"error":"origin not allowed"}"#,
            )
            .await;
        }
        if !is_authorized(&headers, &query, &state.token) {
            return write_response(
                &mut writer_half,
                "401 Unauthorized",
                "application/json",
                br#"{"error":"missing or invalid bearer token"}"#,
            )
            .await;
        }
    }

    // Streaming SSE endpoint: `GET /api/events?after_seq=0&topic=...`
    if method == "GET" && path_only == "/api/events" {
        return handle_sse(writer_half, state, &query).await;
    }

    // JSON API endpoints
    match (method, path_only) {
        ("GET", "/api/health") => {
            let body = json!({
                "ok": true,
                "project": state.project_path,
                "has_ui": state.ui_dir.is_some(),
            })
            .to_string();
            write_response(&mut writer_half, "200 OK", "application/json", body.as_bytes()).await
        }
        ("GET", "/api/status") => match call_daemon(&state.socket_path, "daemon.status", json!({})).await {
            Ok(v) => write_response(&mut writer_half, "200 OK", "application/json", v.to_string().as_bytes()).await,
            Err(e) => {
                let err = json!({ "error": e.to_string() }).to_string();
                write_response(&mut writer_half, "502 Bad Gateway", "application/json", err.as_bytes()).await
            }
        },
        ("POST", "/api/rpc") => {
            let payload: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(e) => {
                    let err = json!({ "error": format!("invalid JSON body: {e}") }).to_string();
                    return write_response(&mut writer_half, "400 Bad Request", "application/json", err.as_bytes()).await;
                }
            };
            let Some(rpc_method) = payload.get("method").and_then(Value::as_str) else {
                return write_response(
                    &mut writer_half,
                    "400 Bad Request",
                    "application/json",
                    br#"{"error":"missing 'method' string"}"#,
                )
                .await;
            };
            let rpc_params = payload.get("params").cloned().unwrap_or_else(|| json!({}));
            match call_daemon(&state.socket_path, rpc_method, rpc_params).await {
                Ok(v) => {
                    let out = json!({ "ok": true, "result": v }).to_string();
                    write_response(&mut writer_half, "200 OK", "application/json", out.as_bytes()).await
                }
                Err(e) => {
                    let out = json!({ "ok": false, "error": e.to_string() }).to_string();
                    write_response(&mut writer_half, "500 Internal Server Error", "application/json", out.as_bytes()).await
                }
            }
        }
        ("GET", _) => serve_static(&mut writer_half, state.ui_dir.as_deref(), path_only).await,
        _ => write_response(&mut writer_half, "404 Not Found", "text/plain", b"Not Found").await,
    }
}

async fn handle_sse(
    mut writer: tokio::net::tcp::WriteHalf<'_>,
    state: Arc<GatewayState>,
    query: &HashMap<String, String>,
) -> std::io::Result<()> {
    let mut cursor = query
        .get("after_seq")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let topic_prefix = query.get("topic").cloned().unwrap_or_default();
    let max_events = query.get("max_events").and_then(|s| s.parse::<usize>().ok());

    let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n";
    writer.write_all(header.as_bytes()).await?;
    writer.flush().await?;

    let mut sent = 0usize;
    let mut shutdown_rx = state.shutdown_rx.clone();

    loop {
        if let Ok(res) = call_daemon(
            &state.socket_path,
            "events.list",
            json!({
                "after_seq": cursor,
                "topic_prefix": topic_prefix,
                "limit": 100,
            }),
        )
        .await
            && let Some(events) = res.get("events").and_then(Value::as_array)
        {
            for ev in events {
                let seq = ev.get("seq").and_then(Value::as_u64).unwrap_or(cursor);
                let topic = ev
                    .get("topic")
                    .and_then(Value::as_str)
                    .unwrap_or("message");
                let frame = format!("id: {seq}\nevent: {topic}\ndata: {ev}\n\n");
                if writer.write_all(frame.as_bytes()).await.is_err() {
                    return Ok(());
                }
                cursor = seq;
                sent += 1;
                if max_events.is_some_and(|m| sent >= m) {
                    let _ = writer.flush().await;
                    return Ok(());
                }
            }
            if !events.is_empty() && writer.flush().await.is_err() {
                return Ok(());
            }
        }

        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    return Ok(());
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(80)) => {}
        }
    }
}

async fn serve_static(
    writer: &mut tokio::net::tcp::WriteHalf<'_>,
    ui_dir: Option<&Path>,
    req_path: &str,
) -> std::io::Result<()> {
    let Some(root) = ui_dir else {
        return write_response(
            writer,
            "200 OK",
            "text/html; charset=utf-8",
            FALLBACK_HTML.as_bytes(),
        )
        .await;
    };

    let rel = req_path.trim_start_matches('/');
    let rel_path = if rel.is_empty() {
        PathBuf::from("index.html")
    } else {
        PathBuf::from(rel)
    };

    // Reject path traversal components.
    if rel_path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
    {
        return write_response(writer, "403 Forbidden", "text/plain", b"Forbidden").await;
    }

    let candidate = root.join(&rel_path);
    let target_file = if candidate.is_file() {
        candidate
    } else {
        let fallback = root.join("index.html");
        if fallback.is_file() {
            fallback
        } else {
            return write_response(writer, "404 Not Found", "text/plain", b"Not Found").await;
        }
    };

    let canonical_target = std::fs::canonicalize(&target_file)?;
    if !canonical_target.starts_with(root) {
        return write_response(writer, "403 Forbidden", "text/plain", b"Forbidden").await;
    }

    let bytes = std::fs::read(&canonical_target)?;
    let mime = content_type_for(&canonical_target);
    write_response(writer, "200 OK", mime, &bytes).await
}

fn content_type_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn is_allowed_origin(origin: &str, port: u16) -> bool {
    origin == format!("http://127.0.0.1:{port}") || origin == format!("http://localhost:{port}")
}

fn is_authorized(
    headers: &HashMap<String, String>,
    query: &HashMap<String, String>,
    expected_token: &str,
) -> bool {
    if let Some(auth) = headers.get("authorization")
        && let Some(bearer) = auth.strip_prefix("Bearer ")
        && bearer.trim() == expected_token
    {
        return true;
    }
    query
        .get("token")
        .is_some_and(|t| t == expected_token)
}

async fn write_response(
    writer: &mut tokio::net::tcp::WriteHalf<'_>,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    writer.write_all(head.as_bytes()).await?;
    writer.write_all(body).await?;
    writer.flush().await
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in q.split('&').filter(|s| !s.is_empty()) {
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(percent_decode(k), percent_decode(v));
        }
    }
    map
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        } else if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_query_strings() {
        let q = parse_query("path=%2Fhome%2Fuser%2Fmusic&command=song.render&theme=dark");
        assert_eq!(q.get("path").unwrap(), "/home/user/music");
        assert_eq!(q.get("command").unwrap(), "song.render");
        assert_eq!(q.get("theme").unwrap(), "dark");
    }

    #[test]
    fn validates_loopback_origins() {
        assert!(is_allowed_origin("http://127.0.0.1:7878", 7878));
        assert!(is_allowed_origin("http://localhost:7878", 7878));
        assert!(!is_allowed_origin("https://evil.example", 7878));
        assert!(!is_allowed_origin("http://127.0.0.1:9999", 7878));
    }
}
