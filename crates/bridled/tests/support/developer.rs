use super::{Songbook, terminal};
use bridle_rpc::call_daemon;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

async fn headless(s: &Songbook, project: &Path) -> Value {
    let home = project.parent().unwrap();
    let out = tokio::process::Command::new(
        Path::new(env!("CARGO_BIN_EXE_bridled")).with_file_name("bridleos"),
    )
    .arg("--socket")
    .arg(&s.socket)
    .args(["--no-autostart", "--headless"])
    .current_dir(project)
    .env("HOME", home)
    .env("XDG_CONFIG_HOME", home.join("config"))
    .env("XDG_STATE_HOME", home.join("state"))
    .output()
    .await
    .unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[tokio::test]
#[ignore = "build bridleos and bridle-tui; requires Python"]
async fn headless_transfer() {
    // Both project bundles share a single daemon and socket on each boot.
    let mut s = Songbook::configured(false, "runner-cli", true).await;
    let home = s.project.parent().unwrap().to_owned();
    let dev = home.join("developer");
    let plugin = home.join("api-health");
    fs::create_dir(&dev).unwrap();
    fs::create_dir(&plugin).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let server = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert_eq!(line, "GET /health HTTP/1.1\r\n");
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            let status = if count.fetch_add(1, Ordering::SeqCst) == 1 {
                "302 Found"
            } else {
                "200 OK"
            };
            stream
                .write_all(
                    format!("HTTP/1.1 {status}\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
        }
    });
    let source = Path::new("../../plugins/api-health");
    let manifest = fs::read_to_string(source.join("plugin.toml")).expect("developer plugin");
    fs::write(
        plugin.join("plugin.toml"),
        manifest.replace("\"8080\"", &format!("\"{port}\"")),
    )
    .unwrap();
    fs::copy(source.join("main.py"), plugin.join("main.py")).unwrap();
    let config = fs::read_to_string(source.join("developer.toml")).unwrap();
    let pin = bridle_plugin::bundle_plugin_dir(&plugin).unwrap().1;
    fs::write(dev.join("bridle.toml"), &config).unwrap();
    bridle_plugin::materialize_plugins(
        &dev,
        &bridle_plugin::BootstrapOptions {
            cache_dir: Some(home.join("cache")),
            ..Default::default()
        },
    )
    .unwrap();
    let socket = s.socket.clone();
    let rpc = |method, mut p: Value| {
        p["path"] = json!(dev);
        call_daemon(&socket, method, p)
    };
    let reflect = || rpc("learning.reflect", json!({}));
    let check = || rpc("command.run", json!({"command":"api.health"}));
    let inspect = || rpc("plugin.inspect", json!({"plugin_id":"api-health"}));
    let prefs = |patch| rpc("learning.preferences", json!({"patch":patch}));
    let first = headless(&s, &dev).await;
    assert!(check().await.is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        rpc(
            "plugin.approve",
            json!({"plugin_id":"api-health","expected_sha256":pin,"capabilities":["process.spawn","net.outbound"]})
        )
        .await
        .unwrap()["status"],
        "active"
    );
    let initial = inspect().await.unwrap();
    assert_eq!(initial["active_sha256"], pin);
    assert_eq!(initial["granted_capabilities"].as_array().unwrap().len(), 2);
    assert!(
        rpc(
            "command.run",
            json!({"command":"api.health","args":{"url":"http://example.invalid"}})
        )
        .await
        .is_err()
    );
    assert_eq!(check().await.unwrap()["healthy"], true);
    let observations = rpc("learning.inspect", json!({})).await.unwrap();
    assert_eq!(observations["evidence"][0]["variant"], "loopback");
    assert_eq!(observations["evidence"][0]["session"], first["session_id"]);
    assert_eq!(reflect().await.unwrap()["diff"], json!({}));
    s.restart_without_planner().await;
    let second = headless(&s, &dev).await;
    assert_ne!(first["session_id"], second["session_id"]);
    assert!(check().await.is_err()); // redirect is not a successful observation
    assert_eq!(reflect().await.unwrap()["diff"], json!({}));
    assert_eq!(check().await.unwrap()["healthy"], true);
    let report = reflect().await.unwrap();
    assert_eq!(report["diff"]["add"]["action"], "api.health", "{report}");
    assert!(report["reason"].as_str().unwrap().contains("2 sessions"));
    assert_eq!(report, reflect().await.unwrap());
    assert_eq!(report["permissions"], json!([]));
    assert!(report["shortcut"].is_null());
    let stale = rpc("learning.reflect", json!({"target":null}))
        .await
        .unwrap();
    assert!(stale["id"].is_string());
    prefs(json!({"quiet_until":4102444800i64})).await.unwrap();
    assert_eq!(reflect().await.unwrap()["suppressed"], "quiet");
    assert!(
        rpc("control.confirm", json!({"proposal":stale}))
            .await
            .is_err()
    );
    prefs(json!({"quiet_until":0,"pinned":true})).await.unwrap();
    assert_eq!(reflect().await.unwrap()["suppressed"], "pinned");
    assert!(
        rpc("control.confirm", json!({"proposal":stale}))
            .await
            .is_err()
    );
    prefs(json!({"pinned":false,"label":"Ping","label_pinned":true}))
        .await
        .unwrap();
    terminal(&s, &dev, &second, "api-deny").await;
    assert_eq!(headless(&s, &dev).await["session_id"], second["session_id"]);
    s.restart_without_planner().await;
    let third = headless(&s, &dev).await;
    let denied = reflect().await.unwrap();
    assert_eq!(denied["suppressed"], "declined");
    assert_eq!(denied["diff"], json!({}));
    assert!(
        rpc("control.confirm", json!({"proposal":stale}))
            .await
            .is_err()
    );
    prefs(json!({"declined":false})).await.unwrap();
    let proposal = rpc("learning.reflect", json!({"target":null}))
        .await
        .unwrap();
    assert_eq!(proposal["diff"]["add"]["label"], "Ping");
    assert_eq!(
        rpc("learning.reflect", json!({"target":null}))
            .await
            .unwrap(),
        proposal
    );
    assert!(prefs(json!({"shortcut":"injected"})).await.is_err());
    let mut bad = proposal.clone();
    bad["diff"]["add"]["action"] = json!("exec");
    assert!(
        rpc("control.confirm", json!({"proposal":bad}))
            .await
            .is_err()
    );
    rpc("learning.configure", json!({"enabled":false}))
        .await
        .unwrap();
    assert_eq!(reflect().await.unwrap()["diff"], json!({}));
    assert!(
        rpc("control.confirm", json!({"proposal":proposal}))
            .await
            .is_err()
    );
    rpc("learning.configure", json!({"enabled":true}))
        .await
        .unwrap();
    terminal(&s, &dev, &third, "api-apply").await;
    assert_eq!(hits.load(Ordering::SeqCst), 3);
    s.restart_without_planner().await;
    let fourth = headless(&s, &dev).await;
    assert_eq!(reflect().await.unwrap()["diff"], json!({}));
    terminal(&s, &dev, &fourth, "shortcut").await;
    assert_eq!(hits.load(Ordering::SeqCst), 4);
    assert_eq!(prefs(json!({})).await.unwrap()["shortcut"], "Ping");
    assert!(
        rpc("learning.preferences", json!({"slot":"view","patch":{}}))
            .await
            .unwrap()["label"]
            .is_null()
    );
    terminal(&s, &dev, &fourth, "remove").await;
    let removed = reflect().await.unwrap();
    assert!(removed["shortcut"].is_null());
    assert_eq!(removed["suppressed"], "declined");
    prefs(json!({"declined":false})).await.unwrap();
    let review = rpc("learning.reflect", json!({"target":null}))
        .await
        .unwrap();
    // A concurrent check changes the reported count, not the reviewed binding.
    assert_eq!(check().await.unwrap()["healthy"], true);
    assert_ne!(reflect().await.unwrap()["reason"], review["reason"]);
    assert_eq!(
        rpc("control.confirm", json!({"proposal":review}))
            .await
            .unwrap(),
        true
    );
    assert_eq!(reflect().await.unwrap()["diff"], json!({}));
    assert_eq!(
        inspect().await.unwrap()["granted_capabilities"],
        initial["granted_capabilities"]
    );
    assert_eq!(fs::read_to_string(dev.join("bridle.toml")).unwrap(), config);
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}
