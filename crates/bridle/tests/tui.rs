#![cfg(target_os = "linux")]

#[test]
#[ignore = "requires workspace binaries, Python, Node, Chromium and Playwright"]
fn companion_survives_terminal_crash() {
    let dir = tempfile::tempdir().unwrap();
    let status = std::process::Command::new("python3")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/terminal.py"))
        .arg(env!("CARGO_BIN_EXE_bridleos"))
        .arg("paired")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
}

// cargo build --offline -p bridled -p bridle-tui && cargo test -p bridle --test tui -- --ignored
#[test]
#[ignore = "requires Python 3, git, bwrap and freshly built sibling binaries"]
fn terminal_clients() {
    let dir = tempfile::tempdir().unwrap();
    let status = std::process::Command::new("python3")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/terminal.py"))
        .arg(env!("CARGO_BIN_EXE_bridleos"))
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
}
