use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output, Stdio},
};

fn cli(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bridleos"));
    cmd.current_dir(dir)
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("XDG_RUNTIME_DIR", dir)
        .env("DISPLAY", ":99")
        .env_remove("WAYLAND_DISPLAY")
        .env("TOKIO_WORKER_THREADS", "2")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}
fn ok(out: Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}
#[test]
fn recovery_works_without_project_or_daemon() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("bridle.toml"), "not valid [").unwrap();
    let safe = |args: &[&str]| ok(cli(dir).arg("--safe").args(args).output().unwrap());
    assert_eq!(safe(&[])["disabled"], json!([]));
    safe(&["disable", "broken"]);
    assert_eq!(safe(&["list"])["disabled"], json!(["broken"]));
    assert_eq!(safe(&["restore"])["personal"], "cli");
    assert_eq!(safe(&[])["disabled"], json!(["broken"]));
    assert_eq!(safe(&["reset"])["disabled"], json!([]));
    assert!(!dir.join("bridle.sock").exists());
    assert!(!dir.join(".bridle").exists());
    assert_eq!(
        fs::read_to_string(dir.join("bridle.toml")).unwrap(),
        "not valid ["
    );
    assert!(
        !cli(dir)
            .args(["--safe", "init"])
            .output()
            .unwrap()
            .status
            .success()
    );
}
// Cargo doesn't build sibling binaries for a single-package test run.
// cargo build -p bridled && cargo test -p bridle --test launch -- --include-ignored
struct Shutdown<'a>(&'a Path);
impl Drop for Shutdown<'_> {
    fn drop(&mut self) {
        let _ = cli(self.0).args(["--no-autostart", "shutdown"]).output();
    }
}

#[test]
#[ignore = "requires a freshly built sibling bridled"]
fn cold_launches_share_daemon_and_session_but_not_clients() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let _shutdown = Shutdown(dir);
    fs::write(
        dir.join("bridle.toml"),
        "[project]\nname='songs'\ndefault_surface='broken'\n",
    )
    .unwrap();
    let alias = dir.join("alias");
    std::os::unix::fs::symlink(dir, &alias).unwrap();
    let a = cli(dir).spawn().unwrap();
    let b = cli(dir)
        .current_dir(&alias)
        .arg("--headless")
        .spawn()
        .unwrap();
    let a = a.wait_with_output().unwrap();
    let b = b.wait_with_output().unwrap();
    let (a, b) = (ok(a), ok(b));
    assert!(a["session_id"].is_string());
    assert_eq!(a["session_id"], b["session_id"]);
    assert_ne!(a["client_id"], b["client_id"]);
    assert!(a["snapshot"].is_object());
    ok(cli(dir).args(["mount", "."]).output().unwrap());
    let fresh = ok(cli(dir).arg("--headless").output().unwrap());
    assert_ne!(fresh["session_id"], a["session_id"]);
}
#[test]
fn failed_override_can_be_listed_and_disabled_before_autostart() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let launch = || {
        cli(dir)
            .args(["--surface", "missing", "--no-autostart"])
            .output()
            .unwrap()
    };
    assert!(!launch().status.success());
    let list = ok(cli(dir).arg("--safe").output().unwrap());
    assert!(
        list["failures"]["missing"]
            .as_str()
            .unwrap()
            .contains("unknown")
    );
    ok(cli(dir)
        .args(["--safe", "disable", "missing"])
        .output()
        .unwrap());
    assert!(String::from_utf8_lossy(&launch().stderr).contains("disabled"));
    for args in [
        ["--surface", "cli", "status"],
        ["--headless", "--surface", "web"],
        ["--safe", "--surface", "cli"],
    ] {
        assert!(!cli(dir).args(args).output().unwrap().status.success());
    }
    assert!(!dir.join("bridle.sock").exists());
}
#[test]
#[ignore = "requires a freshly built sibling bridled"]
fn explicit_surfaces_use_the_live_session_and_approved_gateway_only() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let _shutdown = Shutdown(dir);
    fs::write(
        dir.join("bridle.toml"),
        "[project]\nname='songs'\ndefault_surface='broken'\n",
    )
    .unwrap();
    let snapshot = ok(cli(dir).args(["--surface", "cli"]).output().unwrap());
    assert!(snapshot["snapshot"].is_object());
    let web = cli(dir).args(["--surface", "web"]).output().unwrap();
    assert!(!web.status.success());
    let state = ok(cli(dir).arg("--safe").output().unwrap());
    assert!(
        state["failures"]["web"]
            .as_str()
            .unwrap()
            .contains("api.service")
    );
    let tui = cli(dir).args(["--surface", "tui-chat"]).output().unwrap();
    assert!(String::from_utf8_lossy(&tui.stderr).contains("terminal"));
    assert_eq!(
        ok(cli(dir).output().unwrap())["session_id"],
        snapshot["session_id"]
    );
}
#[test]
fn damaged_preferences_can_be_reset_locally() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let config = dir.join("config/bridle");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("surfaces.json"), "{").unwrap();
    let bad = cli(dir).arg("--safe").output().unwrap();
    assert!(String::from_utf8_lossy(&bad.stderr).contains("--safe reset"));
    ok(cli(dir).args(["--safe", "reset"]).output().unwrap());
    assert_eq!(
        ok(cli(dir).arg("--safe").output().unwrap())["disabled"],
        json!([])
    );
}
#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires util-linux script and a freshly built sibling bridled"]
fn broken_project_default_can_be_recovered_from_a_terminal() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let _shutdown = Shutdown(dir);
    let manifest = "[project]\nname='songs'\ndefault_surface='broken'\n";
    fs::write(dir.join("bridle.toml"), manifest).unwrap();
    let terminal = || {
        Command::new("script")
            .args(["-qec", "exec \"$BRIDLE_BIN\"", "/dev/null"])
            .env("BRIDLE_BIN", env!("CARGO_BIN_EXE_bridleos"))
            .envs(cli(dir).get_envs().filter_map(|(k, v)| v.map(|v| (k, v))))
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .current_dir(dir)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let failed = terminal();
    assert!(!failed.status.success(), "{failed:?}");
    let list = ok(cli(dir).arg("--safe").output().unwrap());
    assert!(
        list["failures"]["broken"]
            .as_str()
            .unwrap()
            .contains("unknown")
    );
    ok(cli(dir)
        .args(["--safe", "disable", "broken"])
        .output()
        .unwrap());
    ok(cli(dir).args(["--safe", "restore"]).output().unwrap());
    let restored = ok(terminal());
    assert!(restored["session_id"].is_string());
    assert_eq!(
        fs::read_to_string(dir.join("bridle.toml")).unwrap(),
        manifest
    );
}
#[test]
#[ignore = "requires a freshly built sibling bridled"]
fn launcher_never_replaces_a_regular_file_at_the_socket_path() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let _shutdown = Shutdown(dir);
    let path = dir.join("bridle.sock");
    fs::write(&path, "keep me").unwrap();
    let out = cli(dir).arg("--headless").output().unwrap();
    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(path).unwrap(), "keep me");
}
