use bridle_plugin::{BootstrapOptions, materialize_plugins, scaffold_python_plugin};
use bridle_rpc::RpcRequest;
use bridled::server::Daemon;
use serde_json::json;
use tempfile::tempdir;

#[tokio::test]
async fn m2_e2e_cwd_app_materialize_mount_catalog_and_unmount() {
    let tmp = tempdir().unwrap();
    let plugin_src = tmp.path().join("plugin-src/echoer");
    scaffold_python_plugin(&plugin_src, "echoer", "Echo tool", "echo.say").unwrap();

    let cwd = tmp.path().join("my-app");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::write(
        cwd.join("bridle.toml"),
        format!(
            r#"[app]
name = "my-app"
default_surface = "cli"

[policy]
require_services = ["exec.sandbox"]

[[plugins]]
id = "echoer"
source = "{}"
"#,
            plugin_src.display()
        ),
    )
    .unwrap();

    // 1. Materialize `./bridle_plugins/echoer` + `bridle.lock`.
    let report = materialize_plugins(
        &cwd,
        &BootstrapOptions {
            cache_dir: Some(tmp.path().join("cache")),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report.materialized.len(), 1);

    // 2. Mount into `bridled` via JSON-RPC `project.mount`.
    let daemon = Daemon::new_in_memory().await.unwrap();
    let cwd_str = std::fs::canonicalize(&cwd).unwrap().display().to_string();

    let mount_resp = daemon
        .handle_request(RpcRequest::new(
            1,
            "project.mount",
            json!({ "path": cwd_str }),
        ))
        .await;
    let mount_res = mount_resp.result.expect("mount should succeed");
    assert_eq!(mount_res["project"], "my-app");
    assert_eq!(mount_res["plugins"][0]["status"], "pending_approval");
    // `exec.sandbox` was required by `[policy]` and not provided -> surfaced clearly.
    assert_eq!(mount_res["missing_required_services"], json!(["exec.sandbox"]));

    // Approve unsandboxed stdio plugin (hash-bound trust stored in GlobalStore).
    let approve = daemon
        .handle_request(RpcRequest::new(
            10,
            "plugin.approve",
            json!({
                "path": cwd_str,
                "plugin_id": "echoer",
                "capabilities": ["process.spawn"],
            }),
        ))
        .await
        .result
        .unwrap();
    assert_eq!(approve["status"], "active");

    // 3. `command.list` and `command.run` work against the materialized `./bridle_plugins/` plugin.
    let cmds = daemon
        .handle_request(RpcRequest::new(
            2,
            "command.list",
            json!({ "path": cwd_str }),
        ))
        .await
        .result
        .unwrap();
    assert_eq!(cmds["commands"][0]["name"], "echo.say");

    let run = daemon
        .handle_request(RpcRequest::new(
            3,
            "command.run",
            json!({ "path": cwd_str, "command": "echo.say", "args": { "msg": "hi" } }),
        ))
        .await
        .result
        .unwrap();
    assert_eq!(run["echo"]["msg"], "hi");

    // 4. `project.unmount` (`bridleos down`) disposes cleanly.
    let unmount = daemon
        .handle_request(RpcRequest::new(
            4,
            "project.unmount",
            json!({ "path": cwd_str }),
        ))
        .await
        .result
        .unwrap();
    assert_eq!(unmount["unmounted"], "my-app");

    daemon.shutdown_all().await;
}
