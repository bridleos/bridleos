#![cfg(target_os = "linux")]

fn rehearse(mode: &str) {
    let root = tempfile::tempdir().unwrap();
    let status = std::process::Command::new("python3")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rehearsal.py"))
        .args([env!("CARGO_BIN_EXE_bridleos"), mode])
        .current_dir(root.path())
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
#[ignore = "cargo build --workspace first; Arch Linux, Python 3.11+, bwrap, Git, Chromium and Playwright on NODE_PATH"]
fn offline_rehearsal() {
    rehearse("fixture");
}

#[test]
#[ignore = "explicit opt-in only: uses Claude subscription for two synthetic previews"]
fn live_claude_rehearsal() {
    if std::env::var("BRIDLE_LIVE_CLAUDE").as_deref() == Ok("synthetic-rehearsal") {
        rehearse("live");
    } else {
        eprintln!("SKIPPED: BRIDLE_LIVE_CLAUDE=synthetic-rehearsal not set; no provider trial");
    }
}
