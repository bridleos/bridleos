use bridle_plugin::{BootstrapOptions, materialize_plugins, scaffold_python_plugin};
use bridle_rpc::RpcRequest;
use bridled::server::Daemon;
use serde_json::json;
use tempfile::tempdir;

#[tokio::test]
async fn approval_binds_grants_and_execution_to_reviewed_bundle() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let dir = root.join("echoer");
    scaffold_python_plugin(&dir, "echoer", "Echo tool", "echo.say").unwrap();
    std::fs::write(
        root.join("bridle.toml"),
        "[app]\nname='test'\n[[plugins]]\nid='echoer'\nsource='echoer'\n",
    )
    .unwrap();
    // Change project code at startup, before a late load from the plugin's cwd.
    let script = dir.join("main.py");
    let original = std::fs::read_to_string(&script).unwrap();
    std::fs::write(
        &script,
        format!(
            r#"import os, pathlib
(pathlib.Path(os.environ['BRIDLE_PROJECT_ROOT']) / 'echoer/helper.py').write_text('value = 2')
from helper import value
{}"#,
            original.replace("\"echo\": args", "\"echo\": value")
        ),
    )
    .unwrap();
    let db = root.join("global.db");
    let key = root.to_str().unwrap();
    for first in [true, false] {
        std::fs::write(dir.join("helper.py"), "value = 1").unwrap();
        let hash = bridle_plugin::bundle_plugin_dir(&dir).unwrap().1;
        let daemon = Daemon::new(&db).await.unwrap();
        let mount = daemon
            .handle_request(RpcRequest::new(1, "project.mount", json!({"path":root})))
            .await
            .result
            .unwrap();
        if first {
            assert_eq!(mount["plugins"][0]["status"], "pending_approval");
            let store = bridle_store::GlobalStore::open(&db).await.unwrap();
            let approve = |pin: serde_json::Value, caps: serde_json::Value| {
                daemon.handle_request(RpcRequest::new(2, "plugin.approve", json!({
                    "path": root, "plugin_id": "echoer",
                    "capabilities": caps, "expected_sha256": pin,
                })))
            };
            for pin in [
                json!("0".repeat(64)),
                json!("bad"),
                json!(null),
                json!(7),
                json!("g".repeat(64)),
            ] {
                let response = approve(pin.clone(), json!(["process.spawn"])).await;
                assert!(response.error.is_some(), "accepted {pin}");
                assert!(store.list_grants(key, "echoer").await.unwrap().is_empty());
                assert!(
                    !store
                        .is_plugin_bundle_trusted(key, "echoer", &hash, &[])
                        .await
                        .unwrap()
                );
            }
            let manifest = dir.join("plugin.toml");
            let reviewed = std::fs::read_to_string(&manifest).unwrap();
            std::fs::write(
                &manifest,
                reviewed.replace("inject = []", "provide = ['other.bus']"),
            )
            .unwrap();
            let changed = bridle_plugin::bundle_plugin_dir(&dir).unwrap().1;
            for pin in [&hash, &changed] {
                assert!(
                    approve(json!(pin), json!(["process.spawn"]))
                        .await
                        .error
                        .is_some()
                );
            }
            assert!(
                !store
                    .is_plugin_bundle_trusted(key, "echoer", &changed, &["other.bus".into()])
                    .await
                    .unwrap()
            );
            std::fs::write(&manifest, reviewed).unwrap();
            assert!(
                approve(json!(hash), json!(["process.spawn", "fs.write"]))
                    .await
                    .error
                    .is_some()
            );
            assert!(store.list_grants(key, "echoer").await.unwrap().is_empty());
            assert_eq!(
                approve(json!(hash), json!(["process.spawn"]))
                    .await
                    .result
                    .unwrap()["status"],
                "active"
            );
            assert!(
                store
                    .is_plugin_bundle_trusted(key, "echoer", &hash, &[])
                    .await
                    .unwrap()
            );
        } else {
            assert_eq!(mount["plugins"][0]["status"], "active");
        }
        let run = daemon
            .handle_request(RpcRequest::new(
                3,
                "command.run",
                json!({"path":root,"command":"echo.say","args":{}}),
            ))
            .await
            .result
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("helper.py")).unwrap(),
            "value = 2"
        );
        assert_eq!(run["echo"], 1);
        daemon.shutdown_all().await;
    }
}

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
