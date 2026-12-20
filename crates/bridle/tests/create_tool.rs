#![cfg(target_os = "linux")]
use serde_json::{Value, json};
use std::process::Command;

#[test]
#[ignore = "requires built bridled, python3 and bwrap"]
fn create_tool() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("bridle.toml"), "[app]\nname='songs'\n").unwrap();
    std::fs::write(project.join("song"), "[C]Hello").unwrap();
    struct Stop(std::path::PathBuf);
    impl Drop for Stop {
        fn drop(&mut self) {
            let _ = Command::new(env!("CARGO_BIN_EXE_bridleos"))
                .arg("--socket")
                .arg(&self.0)
                .arg("shutdown")
                .output();
        }
    }
    let _stop = Stop(root.join("bridle.sock"));
    let invoke = |cwd: &std::path::Path, args: &[&str], ok: bool| {
        let out = Command::new(env!("CARGO_BIN_EXE_bridleos"))
            .current_dir(cwd)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root)
            .env("XDG_RUNTIME_DIR", root)
            .env("XDG_STATE_HOME", root)
            .env("XDG_CONFIG_HOME", root)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(
            out.status.success(),
            ok,
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        if ok {
            serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
        } else {
            Value::String(String::from_utf8_lossy(&out.stderr).into_owned())
        }
    };
    let call = |args: &[&str], ok: bool| invoke(&project, args, ok);
    let ask = "Can you add a tool to transpose chords?";
    let review = call(&["tool", ask], true);
    assert_eq!(review["status"], "verified");
    let hash = review["sha256"].as_str().unwrap();
    assert_eq!(hash.len(), 64);
    let session = call(&["--headless"], true)["session_id"].clone();
    assert!(session.is_string());
    let manifest = project.join("bridle.toml");
    let original = std::fs::read_to_string(&manifest).unwrap();
    let provider = project.join("disabled");
    std::fs::create_dir(&provider).unwrap();
    std::fs::write(
        provider.join("plugin.toml"),
        include_str!("../../../plugins/tool-transpose/contract.toml")
            .replace("generated-transpose", "other"),
    )
    .unwrap();
    std::fs::write(
        &manifest,
        format!("{original}\n[[plugins]]\nid='other'\nenabled=false\nsource='disabled'\n"),
    )
    .unwrap();
    assert!(
        call(&["tool", ask], false)
            .as_str()
            .unwrap()
            .contains("disabled")
    );
    std::fs::write(&manifest, &original).unwrap();
    call(&["tool", ask, "--approve", "wrong"], false);
    assert!(!project.join(".bridle/generated-transpose").exists());
    // Recreate a crash after publication but before daemon approval. Review and
    // dispatch must not grant anything, nor disrupt the parent application.
    let active = project.join(".bridle/generated-transpose");
    std::fs::create_dir_all(active.join("bundle")).unwrap();
    std::fs::write(
        active.join("bridle.toml"),
        "[app]\nname='managed-tool'\n[[plugins]]\nid='generated-transpose'\nsource='bundle'\n",
    )
    .unwrap();
    std::fs::write(
        active.join("bundle/plugin.toml"),
        include_str!("../../../plugins/tool-transpose/contract.toml"),
    )
    .unwrap();
    std::fs::write(
        active.join("bundle/main.py"),
        review["code"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(call(&["tool", ask], true)["source"], "installed");
    call(
        &["tool", ask, "--args", r#"{"chart":"[G]","semitones":2}"#],
        false,
    );
    assert_eq!(call(&["--headless"], true)["session_id"], session);
    call(&["tool", ask, "--rollback"], true);
    std::fs::remove_dir_all(project.join(".bridle/disabled-generated-transpose")).unwrap();
    assert_eq!(
        call(&["tool", ask, "--approve", hash], true)["status"],
        "active"
    );
    assert_eq!(call(&["tool", ask], true)["status"], "available");
    assert_eq!(
        call(
            &[
                "plugin",
                "inspect",
                "generated-transpose",
                "--path",
                ".bridle/generated-transpose"
            ],
            true
        )["active_sha256"],
        hash
    );
    assert_eq!(call(&["--headless"], true)["session_id"], session);
    let args = [
        "tool",
        ask,
        "--args",
        r#"{"chart":"[G/B]A line", "semitones":2}"#,
    ];
    assert_eq!(call(&args, true), json!({"chart":"[A/C#]A line"}));
    // A project with the compatible command already live needs no builder.
    assert_eq!(
        invoke(&active, &args, true),
        json!({"chart":"[A/C#]A line"})
    );
    assert!(!active.join(".bridle/generated-transpose").exists());
    call(
        &["tool", ask, "--args", r#"{"chart":"[G]","semitones":13}"#],
        false,
    );
    call(&["shutdown"], true);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::os::unix::net::UnixStream::connect(&_stop.0).is_ok() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_ne!(call(&["--headless"], true)["session_id"], session);
    assert_eq!(call(&args, true), json!({"chart":"[A/C#]A line"}));
    call(&["tool", ask, "--rollback"], true);
    assert_eq!(call(&["tool", ask], true)["source"], "local");
    let cached = project.join(".bridle/disabled-generated-transpose/bundle/main.py");
    let good = std::fs::read_to_string(&cached).unwrap();
    std::fs::write(&cached, format!("{good}\n# unexpected")).unwrap();
    call(&["tool", ask], false);
    std::fs::write(&cached, &good).unwrap();
    assert_eq!(
        call(&["tool", ask, "--approve", hash], true)["status"],
        "active"
    );
    std::fs::write(active.join("bundle/main.py"), "broken").unwrap();
    call(&["tool", ask, "--rollback"], true);
    assert!(!active.exists());
    std::fs::write(
        &manifest,
        format!("{original}\n[[plugins]]\nid='other'\nsource='unavailable'\n"),
    )
    .unwrap();
    assert!(
        call(&["tool", ask], false)
            .as_str()
            .unwrap()
            .contains("unknown")
    );
    assert_eq!(
        std::fs::read_to_string(project.join("song")).unwrap(),
        "[C]Hello"
    );
    call(&["unmount"], true);
}
