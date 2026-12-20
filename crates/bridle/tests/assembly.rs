#![cfg(target_os = "linux")]

#[test]
#[ignore = "requires Python 3.11 and fresh workspace binaries"]
fn installed_first_use() {
    let root = tempfile::tempdir().unwrap();
    let status = std::process::Command::new("python3")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/assembly.py"))
        .arg(env!("CARGO_BIN_EXE_bridleos"))
        .current_dir(root.path())
        .status()
        .unwrap();
    assert!(status.success());
}
