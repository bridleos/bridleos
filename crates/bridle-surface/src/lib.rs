//! `bridle-surface`: Lightweight local HTTP/HTML preview and adaptive panel server.
//!
//! Serves plugin HTML views (such as `song-to-html`) and a live workspace shell
//! over `127.0.0.1` for viewing in a browser or mounting in a Tauri/WebView window.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bridle_rpc::call_daemon;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tracing::{info, warn};

const WORKSPACE_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Bridle Workspace</title>
  <style>
    :root { color-scheme: dark; }
    body { margin: 0; font-family: system-ui, sans-serif; background: #0f1117; color: #e6edf3; display: grid; grid-template-columns: 320px 1fr; height: 100vh; }
    aside { border-right: 1px solid #262b36; padding: 1rem; overflow-y: auto; }
    main { display: flex; flex-direction: column; height: 100vh; }
    header { padding: 0.75rem 1rem; border-bottom: 1px solid #262b36; display: flex; gap: 0.5rem; align-items: center; }
    input, button { background: #161b22; color: #e6edf3; border: 1px solid #30363d; border-radius: 6px; padding: 0.45rem 0.65rem; font-size: 0.9rem; }
    button { cursor: pointer; }
    button:hover { border-color: #58a6ff; }
    iframe { flex: 1; border: none; background: #121216; }
    pre { background: #161b22; padding: 0.75rem; border-radius: 6px; font-size: 0.8rem; overflow-x: auto; }
    h2 { font-size: 0.9rem; text-transform: uppercase; letter-spacing: 0.06em; color: #8b949e; }
  </style>
</head>
<body>
  <aside>
    <h1 style="margin-top:0;font-size:1.25rem;">Bridle</h1>
    <h2>Daemon Status</h2>
    <pre id="status">Loading...</pre>
    <button onclick="loadStatus()">Refresh</button>
  </aside>
  <main>
    <header>
      <input id="cmd" value="song.render" placeholder="command" style="width:150px;" />
      <input id="file" placeholder="/path/to/song.txt" style="flex:1;" />
      <button onclick="renderPreview()">Render Preview</button>
    </header>
    <iframe id="preview" title="Plugin Preview"></iframe>
  </main>
  <script>
    const PROJECT_PATH = "__PROJECT_PATH__";
    async function loadStatus() {
      const r = await fetch('/api/status');
      document.getElementById('status').textContent = JSON.stringify(await r.json(), null, 2);
    }
    function renderPreview() {
      const cmd = encodeURIComponent(document.getElementById('cmd').value);
      const file = encodeURIComponent(document.getElementById('file').value);
      const path = encodeURIComponent(PROJECT_PATH);
      document.getElementById('preview').src = `/preview?path=${path}&command=${cmd}&file=${file}&theme=dark`;
    }
    loadStatus();
  </script>
</body>
</html>
"#;

/// Serve the Bridle local workspace & HTML preview surface on `127.0.0.1:<port>`.
pub async fn serve_surface(
    socket_path: PathBuf,
    project_path: PathBuf,
    port: u16,
) -> std::io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let addr = listener.local_addr()?;
    info!(url = %format!("http://{addr}"), "bridle-surface listening");

    let sock = Arc::new(socket_path);
    let proj = Arc::new(
        std::fs::canonicalize(&project_path)
            .unwrap_or(project_path)
            .display()
            .to_string(),
    );

    loop {
        let (stream, _) = listener.accept().await?;
        let sock = sock.clone();
        let proj = proj.clone();
        tokio::spawn(async move {
            if let Err(err) = handle_http(stream, &sock, &proj).await {
                warn!(error = %err, "surface http connection error");
            }
        });
    }
}

async fn handle_http(
    mut stream: TcpStream,
    socket_path: &Path,
    project_path: &str,
) -> std::io::Result<()> {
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
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).await?;
        let trimmed = header.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse().unwrap_or(0);
        }
    }

    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body).await?;
    }

    let (path_only, query_str) = target.split_once('?').unwrap_or((target, ""));
    let query = parse_query(query_str);

    let (status, content_type, resp_body) = match (method, path_only) {
        ("GET", "/") => (
            "200 OK",
            "text/html; charset=utf-8",
            WORKSPACE_HTML.replace("__PROJECT_PATH__", project_path),
        ),
        ("GET", "/api/status") => match call_daemon(socket_path, "daemon.status", json!({})).await {
            Ok(v) => ("200 OK", "application/json", v.to_string()),
            Err(e) => (
                "502 Bad Gateway",
                "application/json",
                json!({ "error": e.to_string() }).to_string(),
            ),
        },
        ("POST", "/api/run") => {
            let payload: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            match call_daemon(socket_path, "command.run", payload).await {
                Ok(v) => ("200 OK", "application/json", v.to_string()),
                Err(e) => (
                    "500 Internal Server Error",
                    "application/json",
                    json!({ "error": e.to_string() }).to_string(),
                ),
            }
        }
        ("GET", "/preview") => {
            let proj = query
                .get("path")
                .map(String::as_str)
                .unwrap_or(project_path);
            let cmd = query
                .get("command")
                .map(String::as_str)
                .unwrap_or("song.render");
            let mut args = serde_json::Map::new();
            if let Some(file) = query.get("file")
                && !file.is_empty()
            {
                args.insert("file".into(), json!(file));
            }
            if let Some(theme) = query.get("theme") {
                args.insert("theme".into(), json!(theme));
            }
            match call_daemon(
                socket_path,
                "command.run",
                json!({ "path": proj, "command": cmd, "args": Value::Object(args) }),
            )
            .await
            {
                Ok(v) => {
                    let html = v
                        .get("html")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| format!("<pre>{}</pre>", v));
                    ("200 OK", "text/html; charset=utf-8", html)
                }
                Err(e) => (
                    "500 Internal Server Error",
                    "text/html; charset=utf-8",
                    format!("<pre>Preview error: {e}</pre>"),
                ),
            }
        }
        _ => ("404 Not Found", "text/plain", "Not Found".into()),
    };

    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        resp_body.len(),
        resp_body
    );
    writer_half.write_all(response.as_bytes()).await?;
    writer_half.flush().await?;
    Ok(())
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
}
