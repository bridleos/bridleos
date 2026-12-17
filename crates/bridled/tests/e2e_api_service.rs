use std::path::PathBuf;

use bridle_plugin::{BootstrapOptions, materialize_plugins, scaffold_python_plugin};
use bridle_rpc::call_daemon;
use bridle_surface::{SurfaceConfig, start_surface};
use bridled::server::{Daemon, serve};
use serde_json::{Value, json};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn raw_http(addr: std::net::SocketAddr, req: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(req.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    String::from_utf8_lossy(&buf).into_owned()
}

#[tokio::test]
async fn m3_e2e_api_service_static_bundle_rpc_auth_origin_and_sse() {
    let tmp = tempdir().unwrap();
    let socket = tmp.path().join("bridle.sock");

    // 1. Create a tool plugin + a static-assets UI plugin.
    let tool_src = tmp.path().join("src/tool");
    scaffold_python_plugin(&tool_src, "demo-tool", "Demo tool", "demo.ping").unwrap();

    let ui_src = tmp.path().join("src/ui-demo");
    std::fs::create_dir_all(ui_src.join("dist")).unwrap();
    std::fs::write(
        ui_src.join("plugin.toml"),
        r#"[plugin]
id = "ui-demo"
version = "0.1.0"

[runtime]
kind = "static-assets"
assets_dir = "./dist"

[capabilities]
allow = ["ui.view"]
"#,
    )
    .unwrap();
    std::fs::write(ui_src.join("dist/index.html"), "<html><body>Demo UI</body></html>").unwrap();

    let cwd = tmp.path().join("app");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::write(
        cwd.join("bridle.toml"),
        format!(
            r#"[app]
name = "demo-app"
default_surface = "web"

[surface.web]
ui_plugin = "ui-demo"

[[plugins]]
id = "demo-tool"
source = "{}"

[[plugins]]
id = "ui-demo"
source = "{}"
"#,
            tool_src.display(),
            ui_src.display()
        ),
    )
    .unwrap();

    materialize_plugins(
        &cwd,
        &BootstrapOptions {
            cache_dir: Some(tmp.path().join("cache")),
            ..Default::default()
        },
    )
    .unwrap();

    // 2. Start bridled on a temporary Unix socket.
    let daemon = Daemon::new_in_memory().await.unwrap();
    let sock_clone = socket.clone();
    let daemon_clone = daemon.clone();
    let server_task = tokio::spawn(async move {
        let _ = serve(daemon_clone, &sock_clone).await;
    });

    // Wait briefly for socket to bind.
    for _ in 0..40 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let cwd_str = std::fs::canonicalize(&cwd).unwrap().display().to_string();
    let mount = call_daemon(&socket, "project.mount", json!({ "path": cwd_str }))
        .await
        .unwrap();
    assert_eq!(mount["project"], "demo-app");

    // Approve unsandboxed stdio tool plugin; static-assets UI plugin auto-applied.
    let approve = call_daemon(
        &socket,
        "plugin.approve",
        json!({
            "path": cwd_str,
            "plugin_id": "demo-tool",
            "capabilities": ["process.spawn"],
        }),
    )
    .await
    .unwrap();
    assert_eq!(approve["status"], "active");

    // Daemon-owned `api.start` fails closed because no `api.service` host plugin is mounted.
    assert!(
        call_daemon(&socket, "api.start", json!({ "path": cwd_str }))
            .await
            .is_err()
    );

    let assets = call_daemon(
        &socket,
        "plugin.assets_dir",
        json!({ "path": cwd_str, "plugin_id": "ui-demo" }),
    )
    .await
    .unwrap();
    let ui_dir = PathBuf::from(assets["assets_dir"].as_str().unwrap());

    // 3. Start api.service gateway on ephemeral loopback port.
    let surface = start_surface(SurfaceConfig {
        socket_path: socket.clone(),
        project_path: cwd.clone(),
        ui_dir: Some(ui_dir),
        bind_addr: "127.0.0.1:0".into(),
        allow_non_loopback: false,
        auth_token: Some("test-secret-token".into()),
    })
    .await
    .unwrap();

    // 4a. Static index.html serves cleanly.
    let index_resp = raw_http(
        surface.addr,
        "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(index_resp.starts_with("HTTP/1.1 200 OK"));
    assert!(index_resp.contains("Demo UI"));

    // 4b. Path traversal is rejected.
    let traversal = raw_http(
        surface.addr,
        "GET /../plugin.toml HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(traversal.starts_with("HTTP/1.1 403 Forbidden"));

    // 4c. Missing bearer token on /api/rpc is rejected (401).
    let unauth = raw_http(
        surface.addr,
        "POST /api/rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
    )
    .await;
    assert!(unauth.starts_with("HTTP/1.1 401 Unauthorized"));

    // 4d. Evil Origin header is rejected (403).
    let bad_origin = raw_http(
        surface.addr,
        "POST /api/rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: https://evil.example\r\nAuthorization: Bearer test-secret-token\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
    )
    .await;
    assert!(bad_origin.starts_with("HTTP/1.1 403 Forbidden"));

    // 4e. Authorized POST /api/rpc invokes `command.run` on bridled.
    let rpc_body = json!({
        "method": "command.run",
        "params": { "path": cwd_str, "command": "demo.ping", "args": { "hello": "world" } }
    })
    .to_string();
    let rpc_req = format!(
        "POST /api/rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer test-secret-token\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        rpc_body.len(),
        rpc_body
    );
    let rpc_resp = raw_http(surface.addr, &rpc_req).await;
    assert!(rpc_resp.starts_with("HTTP/1.1 200 OK"));
    let body_json: Value =
        serde_json::from_str(rpc_resp.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(body_json["ok"], true);
    assert_eq!(body_json["result"]["echo"]["hello"], "world");

    // 4f. Privileged daemon RPCs (process.start, plugin.approve, daemon.shutdown) are blocked (403).
    for forbidden in ["process.start", "plugin.approve", "plugin.mutate", "daemon.shutdown", "events.emit"] {
        let f_body = json!({ "method": forbidden, "params": {} }).to_string();
        let f_req = format!(
            "POST /api/rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer test-secret-token\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            f_body.len(),
            f_body
        );
        let f_resp = raw_http(surface.addr, &f_req).await;
        assert!(
            f_resp.starts_with("HTTP/1.1 403 Forbidden"),
            "expected 403 for {forbidden}, got: {f_resp}"
        );
    }

    // 4g. Non-object `params` (e.g. `[]`) is rejected (400) so path pinning cannot be bypassed.
    let arr_body = json!({ "method": "events.list", "params": [] }).to_string();
    let arr_req = format!(
        "POST /api/rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer test-secret-token\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        arr_body.len(),
        arr_body
    );
    let arr_resp = raw_http(surface.addr, &arr_req).await;
    assert!(arr_resp.starts_with("HTTP/1.1 400 Bad Request"));

    // 4h. Oversized Content-Length is rejected (413) before allocation.
    let huge_req = "POST /api/rpc HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer test-secret-token\r\nContent-Length: 999999999\r\nConnection: close\r\n\r\n";
    let huge_resp = raw_http(surface.addr, huge_req).await;
    assert!(huge_resp.starts_with("HTTP/1.1 413 Payload Too Large"));

    // 4h. Unknown /api/* path returns 404 (not SPA index.html).
    let unknown_api = raw_http(
        surface.addr,
        "GET /api/ws?token=test-secret-token HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(unknown_api.starts_with("HTTP/1.1 404 Not Found"));

    // 4i. SSE endpoint streams `command.completed` using spec's `?after=0` cursor.
    let sse_req = "GET /api/events?after=0&topic=command.&max_events=1&token=test-secret-token HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    let sse_resp = raw_http(surface.addr, sse_req).await;
    assert!(sse_resp.starts_with("HTTP/1.1 200 OK"));
    assert!(sse_resp.contains("text/event-stream"));
    assert!(sse_resp.contains("event: command.completed"));
    assert!(sse_resp.contains("\"command\":\"demo.ping\""));

    surface.shutdown();

    // 5. Verify daemon-owned `api.start` / `api.info` / `api.stop` succeeds when `api-http-ws` is mounted & approved.
    let api_src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("plugins/api-http-ws");
    let cwd2 = tmp.path().join("app-with-api");
    std::fs::create_dir_all(&cwd2).unwrap();
    std::fs::write(
        cwd2.join("bridle.toml"),
        format!(
            r#"[app]
name = "api-app"
default_surface = "web"

[surface.web]
ui_plugin = "ui-demo"
bind = "127.0.0.1:0"

[[plugins]]
id = "api-http-ws"
source = "{}"
role = "host"

[[plugins]]
id = "ui-demo"
source = "{}"
"#,
            api_src.display(),
            ui_src.display()
        ),
    )
    .unwrap();
    materialize_plugins(
        &cwd2,
        &BootstrapOptions {
            cache_dir: Some(tmp.path().join("cache2")),
            ..Default::default()
        },
    )
    .unwrap();
    let cwd2_str = std::fs::canonicalize(&cwd2).unwrap().display().to_string();
    let _ = call_daemon(&socket, "project.mount", json!({ "path": cwd2_str }))
        .await
        .unwrap();
    let app_ok = call_daemon(
        &socket,
        "plugin.approve",
        json!({
            "path": cwd2_str,
            "plugin_id": "api-http-ws",
            "capabilities": ["process.spawn", "service.provide.host"],
        }),
    )
    .await
    .unwrap();
    assert_eq!(app_ok["status"], "active");

    let started = call_daemon(&socket, "api.start", json!({ "path": cwd2_str }))
        .await
        .unwrap();
    assert_eq!(started["running"], true);
    let addr: std::net::SocketAddr = started["addr"].as_str().unwrap().parse().unwrap();
    let page = raw_http(
        addr,
        "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(page.starts_with("HTTP/1.1 200 OK"));
    assert!(page.contains("Demo UI"));

    let info = call_daemon(&socket, "api.info", json!({ "path": cwd2_str }))
        .await
        .unwrap();
    assert_eq!(info["running"], true);

    let stopped = call_daemon(&socket, "api.stop", json!({ "path": cwd2_str }))
        .await
        .unwrap();
    assert_eq!(stopped["stopped"], true);

    let _ = call_daemon(&socket, "daemon.shutdown", json!({})).await;
    let _ = server_task.await;
}
