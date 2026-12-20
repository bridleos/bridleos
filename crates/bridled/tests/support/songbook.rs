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
    // Persistent rehearsals run the shipped host, not a per-domain test daemon.
    async fn host(
        socket: PathBuf,
        persistent: bool,
        live_core: bool,
    ) -> tokio::task::JoinHandle<()> {
        if persistent {
            let home = socket.parent().unwrap();
            // This module is also compiled for nonpersistent library tests.
            let Some(binary) = option_env!("CARGO_BIN_EXE_bridled") else {
                panic!("persistent integration test requires the shipped daemon");
            };
            let mut child = tokio::process::Command::new(binary)
                .arg("--socket")
                .arg(&socket)
                .arg("--global-db")
                .arg(home.join("global.db"))
                .env("HOME", home)
                .env("TOKIO_WORKER_THREADS", "2")
                .env("XDG_CONFIG_HOME", home.join("config"))
                .env("XDG_STATE_HOME", home.join("state"))
                .stdout(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            tokio::spawn(async move { assert!(child.wait().await.unwrap().success()) })
        } else {
            let mut daemon = Daemon::new_in_memory().await.unwrap();
            if live_core {
                assert_eq!(
                    std::env::var("BRIDLE_LIVE_CODEX").as_deref(),
                    Ok("synthetic-songbook")
                );
                let path = PathBuf::from(std::env::var_os("BRIDLE_CODEX_CORE").unwrap());
                let pin = std::env::var("BRIDLE_CODEX_CORE_SHA256").unwrap();
                daemon.enable_codex(&path, &pin).unwrap();
            }
            #[cfg(test)]
            if let Some(path) = std::env::var_os("BRIDLE_TEST_CODEX_CORE") {
                assert!(!live_core);
                let pin = std::env::var("BRIDLE_TEST_CODEX_CORE_SHA256").unwrap();
                daemon.enable_codex(&PathBuf::from(path), &pin).unwrap();
            }
            tokio::spawn(async move { serve(daemon, socket).await.unwrap() })
        }
    }

    pub async fn start() -> Self {
        Self::fixture(false).await
    }

    pub async fn fixture(with_runner: bool) -> Self {
        Self::with_provider(with_runner, "runner-cli").await
    }

    pub async fn with_provider(with_runner: bool, provider: &str) -> Self {
        Self::configured(with_runner, provider, false).await
    }

    pub async fn configured(with_runner: bool, provider: &str, persistent: bool) -> Self {
        Self::with_core(with_runner, provider, persistent, false).await
    }

    pub async fn with_core(
        with_runner: bool,
        provider: &str,
        persistent: bool,
        live_core: bool,
    ) -> Self {
        let routed = provider == "agent-router";
        let provider = if routed { "agent-codex" } else { provider };
        let seconds = if provider == "runner-cli" { 10 } else { 90 };
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("daemon.sock");
        let server = Self::host(socket.clone(), persistent, live_core).await;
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
            if persistent && path == &project {
                use std::io::Write;
                let mut file = fs::OpenOptions::new()
                    .append(true)
                    .open(path.join("bridle.toml"))
                    .unwrap();
                writeln!(
                    file,
                    "[[plugins]]\nid = \"adaptation-stage\"\nsource = \"{}/adaptation-stage\"",
                    plugins.display()
                )
                .unwrap();
            }
            if with_runner && path == &project {
                use std::io::Write;
                let mut file = fs::OpenOptions::new()
                    .append(true)
                    .open(path.join("bridle.toml"))
                    .unwrap();
                writeln!(
                    file,
                    r#"[agent]
runner_cmd=["python3","-I","agent.py"]
verify_cmd=["python3","-I","-c","assert open('charts/Dawn.txt').read() == '[C]Morning'"]
max_runtime_seconds={seconds}
[[plugins]]
id="sandbox-worktree"
role="host"
source="{0}/sandbox-worktree"
[[plugins]]
id="budget-default"
role="host"
source="{0}/budget-default"
[[plugins]]
id="{provider}"
source="{0}/{provider}"
[[plugins]]
id="mcp-server"
source="{0}/mcp-server"
[[plugins]]
id="skills-music"
source="{0}/skills-music""#,
                    plugins.display()
                )
                .unwrap();
                if routed {
                    for id in ["agent-claude-code", "agent-router"] {
                        writeln!(
                            file,
                            "[[plugins]]\nid=\"{id}\"\nsource=\"{}/{id}\"",
                            plugins.display()
                        )
                        .unwrap();
                    }
                }
                fs::write(path.join("agent.py"), include_str!("offline_agent.py")).unwrap();
                for args in [
                    vec!["init", "-q"],
                    vec!["add", "charts", "agent.py"],
                    vec![
                        "-c",
                        "user.name=Fixture",
                        "-c",
                        "user.email=test@example.org",
                        "commit",
                        "-qm",
                        "fixture",
                    ],
                ] {
                    assert!(
                        std::process::Command::new("git")
                            .args(args)
                            .current_dir(path)
                            .status()
                            .unwrap()
                            .success()
                    );
                }
            }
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
        if persistent {
            let res = call_daemon(&socket,"plugin.approve",json!({"path":project,"plugin_id":"adaptation-stage","capabilities":["process.spawn"]})).await.unwrap();
            assert_eq!(res["status"], "active");
        }
        if with_runner {
            for (id, caps) in [
                (
                    "sandbox-worktree",
                    json!(["process.spawn", "fs.write", "service.provide.host"]),
                ),
                (
                    "budget-default",
                    json!(["process.spawn", "service.provide.host"]),
                ),
                (provider, json!(["process.spawn"])),
                ("mcp-server", json!(["process.spawn"])),
                ("skills-music", json!(["process.spawn"])),
            ] {
                let res = call_daemon(
                    &socket,
                    "plugin.approve",
                    json!({"path":project,"plugin_id":id,"capabilities":caps}),
                )
                .await
                .unwrap();
                assert_eq!(res["status"], "active", "{res}");
            }
        }
        if routed {
            for id in ["agent-claude-code", "agent-router"] {
                let res = call_daemon(
                    &socket,
                    "plugin.approve",
                    json!({"path":project,"plugin_id":id,"capabilities":["process.spawn"]}),
                )
                .await
                .unwrap();
                assert_eq!(res["status"], "active");
            }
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

    pub async fn restart_without_planner(&mut self) {
        call_daemon(&self.socket, "daemon.shutdown", json!({}))
            .await
            .unwrap();
        (&mut self.server).await.unwrap();
        assert!(!self.socket.exists(), "old daemon left a stale socket");
        let file = self.project.join("bridle.toml");
        let config = fs::read_to_string(&file).unwrap();
        if !config.contains("id = \"adaptation-stage\"\nenabled = false") {
            fs::write(
                file,
                config.replace(
                    "id = \"adaptation-stage\"",
                    "id = \"adaptation-stage\"\nenabled = false",
                ),
            )
            .unwrap();
        }
        self.server = Self::host(self.socket.clone(), true, false).await;
        for _ in 0..100 {
            if self.socket.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let args = json!({"path":self.project});
        let mount = call_daemon(&self.socket, "project.mount", args.clone())
            .await
            .unwrap();
        assert!(!mount.to_string().contains("adaptation-stage"));
        self.api = call_daemon(&self.socket, "api.start", args).await.unwrap();
    }
}
