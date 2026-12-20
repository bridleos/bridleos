use bridle_rpc::call_daemon;
use bridled::server::{Daemon, serve};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};

pub struct Songbook {
    pub socket: PathBuf,
    pub project: PathBuf,
    pub other: PathBuf,
    pub api: Value,
    server: tokio::task::JoinHandle<()>,
    _tmp: tempfile::TempDir,
}

impl Drop for Songbook {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Songbook {
    pub async fn start() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("daemon.sock");
        let daemon = Daemon::new_in_memory().await.unwrap();
        let sock = socket.clone();
        let server = tokio::spawn(async move { serve(daemon, sock).await.unwrap() });
        for _ in 0..100 {
            if socket.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let project = tmp.path().join("band");
        let other = tmp.path().join("other");
        let plugins = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../plugins")
            .canonicalize()
            .unwrap();
        for path in [&project, &other] {
            fs::create_dir_all(path.join("charts")).unwrap();
            fs::write(
                path.join("charts/Dawn.txt"),
                if path == &project {
                    "[C]Morning"
                } else {
                    "Private rehearsal"
                },
            )
            .unwrap();
            fs::write(path.join("charts/Dusk.txt"), "[G]Night").unwrap();
            fs::write(
                path.join("bridle.toml"),
                format!(
                    r#"[app]
name = "Songbook"
default_surface = "web"
[surface.web]
ui_plugin = "songbook-web"
bind = "127.0.0.1:0"
[[plugins]]
id = "api-http-ws"
source = "{0}/api-http-ws"
role = "host"
[[plugins]]
id = "song-to-html"
source = "{0}/song-to-html"
[[plugins]]
id = "songbook-web"
source = "{0}/songbook-web"
"#,
                    plugins.display()
                ),
            )
            .unwrap();
            bridle_plugin::materialize_plugins(
                path,
                &bridle_plugin::BootstrapOptions {
                    cache_dir: Some(tmp.path().join("cache")),
                    ..Default::default()
                },
            )
            .unwrap();
            call_daemon(&socket, "project.mount", json!({"path":path}))
                .await
                .unwrap();
        }
        for (id, caps) in [
            (
                "api-http-ws",
                json!(["process.spawn", "service.provide.host"]),
            ),
            ("song-to-html", json!(["process.spawn"])),
        ] {
            let res = call_daemon(
                &socket,
                "plugin.approve",
                json!({"path":project,"plugin_id":id,"capabilities":caps}),
            )
            .await
            .unwrap();
            assert_eq!(res["status"], "active");
        }
        let api = call_daemon(&socket, "api.start", json!({"path":project}))
            .await
            .unwrap();
        Self {
            socket,
            project,
            other,
            api,
            server,
            _tmp: tmp,
        }
    }
}
