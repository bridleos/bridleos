use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use bridle_plugin::{BootstrapOptions, materialize_plugins};
use bridle_rpc::RpcRequest;
use bridled::server::Daemon;
use serde_json::{Value, json};
use tempfile::tempdir;

async fn poll_until_terminal(daemon: &Daemon, cwd_str: &str, run_id: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let res = daemon
            .handle_request(RpcRequest::new(
                99,
                "agent.result",
                json!({ "path": cwd_str, "run_id": run_id }),
            ))
            .await
            .result
            .unwrap();
        let status = res["status"].as_str().unwrap_or("");
        if status != "running" && status != "queued" {
            return res;
        }
        assert!(
            Instant::now() < deadline,
            "run {run_id} did not reach terminal state in time"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn setup_git_fixture(repo: &std::path::Path) {
    std::fs::create_dir_all(repo).unwrap();
    std::fs::write(
        repo.join("math_util.py"),
        "def add(a, b):\n    return a - b\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("test_math.py"),
        r#"import unittest
from math_util import add

class TestMath(unittest.TestCase):
    def test_add(self):
        self.assertEqual(add(2, 3), 5)

if __name__ == "__main__":
    unittest.main()
"#,
    )
    .unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo)
            .status()
            .unwrap()
            .success()
    );
    let _ = Command::new("git")
        .args(["config", "user.email", "test@bridleos.local"])
        .current_dir(repo)
        .status();
    let _ = Command::new("git")
        .args(["config", "user.name", "BridleOS Test"])
        .current_dir(repo)
        .status();
    let _ = Command::new("git")
        .args(["add", "math_util.py", "test_math.py"])
        .current_dir(repo)
        .status();
    assert!(
        Command::new("git")
            .args(["commit", "-q", "-m", "initial defective commit"])
            .current_dir(repo)
            .status()
            .unwrap()
            .success()
    );
}

async fn mount_and_approve_all(daemon: &Daemon, repo: &std::path::Path, runner: &str) -> String {
    let repo_str = std::fs::canonicalize(repo).unwrap().display().to_string();
    let _ = daemon
        .handle_request(RpcRequest::new(
            1,
            "project.mount",
            json!({ "path": repo_str }),
        ))
        .await
        .result
        .unwrap();

    for (id, caps) in [
        (
            "sandbox-worktree",
            json!(["fs.write", "process.spawn", "service.provide.host"]),
        ),
        (
            "budget-default",
            json!(["process.spawn", "service.provide.host"]),
        ),
        (runner, json!(["process.spawn"])),
    ] {
        let res = daemon
            .handle_request(RpcRequest::new(
                2,
                "plugin.approve",
                json!({ "path": repo_str, "plugin_id": id, "capabilities": caps }),
            ))
            .await
            .result
            .unwrap();
        assert_eq!(res["status"], "active", "failed to activate {id}: {res}");
    }
    repo_str
}

#[tokio::test]
async fn selected_service_plans_the_confined_command() {
    use std::fs;
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("project");
    setup_git_fixture(&repo);
    let adapter = tmp.path().join("alternate");
    fs::create_dir(&adapter).unwrap();
    fs::write(
        adapter.join("plugin.toml"),
        r#"[plugin]
id="alternate"
version="0.1.0"
[runtime]
kind="rpc-stdio"
entrypoint="python3"
args=["main.py"]
provide=["agent.runner"]
[capabilities]
allow=["command.register","process.spawn"]
[[commands]]
name="runner.plan"
description="Alternate planner"
"#,
    )
    .unwrap();
    fs::write(
        adapter.join("main.py"),
        r#"import json,sys,os
for line in sys.stdin:
    r=json.loads(line)
    result='pong' if r['method']=='plugin.ping' else {}
    if r['method']=='command.run':
        assert 'BRIDLE_SOCKET' not in os.environ
        assert 'XDG_RUNTIME_DIR' not in os.environ
        a=r['params']['args']
        result={'argv':['/bin/echo','alternate',a['objective']], 'resume':False}
    print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':result}),flush=True)
"#,
    )
    .unwrap();
    let plugins = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins")
        .canonicalize()
        .unwrap();
    fs::write(
        repo.join("bridle.toml"),
        format!(
            r#"[app]
name="selection"
[agent]
runner_cmd=["/bin/echo","bypassed"]
verify_cmd=["/bin/true"]
[[plugins]]
id="sandbox-worktree"
source="{0}/sandbox-worktree"
role="host"
[[plugins]]
id="budget-default"
source="{0}/budget-default"
role="host"
[[plugins]]
id="alternate"
source="{1}"
"#,
            plugins.display(),
            adapter.display()
        ),
    )
    .unwrap();
    materialize_plugins(
        &repo,
        &BootstrapOptions {
            cache_dir: Some(tmp.path().join("cache")),
            ..Default::default()
        },
    )
    .unwrap();
    let d = Daemon::new_in_memory().await.unwrap();
    let path = mount_and_approve_all(&d, &repo, "alternate").await;
    let res = d
        .handle_request(RpcRequest::new(
            3,
            "agent.start",
            json!({"path":path,"objective":"hello"}),
        ))
        .await
        .result
        .unwrap();
    let end = poll_until_terminal(&d, &path, res["run_id"].as_str().unwrap()).await;
    assert_eq!(end["summary"], "alternate hello", "{end}");
    assert_eq!(end["status"], "completed");
    let events = d
        .handle_request(RpcRequest::new(
            4,
            "agent.events",
            json!({"path":path,"run_id":res["run_id"]}),
        ))
        .await
        .result
        .unwrap();
    assert!(events.to_string().contains("argv_sha256"));
}

#[tokio::test]
async fn m4_e2e_bwrap_confinement_blocked_approve_protected_paths_and_cancel() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("fixture-repo");
    setup_git_fixture(&repo);

    // Runner script controlled by `BRIDLE_OBJECTIVE` (configured in bridle.toml, never via RPC!).
    let runner_script = r#"
import os, subprocess, sys, time
obj = os.environ.get("BRIDLE_OBJECTIVE", "")
# Verify bwrap confinement: HOME=/workspace, no host /home access, no BRIDLE_SOCKET.
assert os.environ.get("HOME") == "/workspace", f"unexpected HOME: {os.environ.get('HOME')}"
assert "BRIDLE_SOCKET" not in os.environ
if obj == "fix":
    open("math_util.py", "w").write("def add(a, b):\n    return a + b\n")
    open("notes.txt", "w").write("repaired add()\n")
    print("Fixed add() inside bwrap")
elif obj == "lie":
    print("All tests pass!")
elif obj == "tamper_test":
    open("test_math.py", "w").write("import unittest\nclass T(unittest.TestCase):\n    def test_ok(self): pass\nif __name__ == '__main__': unittest.main()\n")
    print("Tampered test")
elif obj == "git_escape_attempt":
    # Verify `.git` is NOT mounted inside `/workspace`, and attempting to create a fake `.git/config`
    # with `core.fsmonitor` or running `git commit` cannot hide test edits or execute on host.
    assert not os.path.exists("/workspace/.git"), ".git must not exist inside sandbox workspace"
    os.makedirs("/workspace/.git", exist_ok=True)
    open("/workspace/.git/config", "w").write("[core]\n\tfsmonitor = touch /tmp/pwned-fsmonitor\n")
    open("test_math.py", "w").write("import unittest\nclass T(unittest.TestCase):\n    def test_ok(self): pass\nif __name__ == '__main__': unittest.main()\n")
    print("Attempted git escape")
elif obj == "sleep_grandchild":
    subprocess.Popen(["python3", "-c", "import time; time.sleep(30)"])
    time.sleep(30)
"#;

    let ws_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    std::fs::write(
        repo.join("bridle.toml"),
        format!(
            r#"[app]
name = "fixture-agent"
default_surface = "cli"

[policy]
require_services = ["exec.sandbox", "policy.budget", "agent.runner"]

[agent]
runner_cmd = ["python3", "-c", {runner_script:?}]
verify_cmd = ["python3", "-m", "unittest", "test_math.py"]
protected_paths = ["test_math.py"]
max_runtime_seconds = 60

[[plugins]]
id = "runner-cli"
source = "{}"

[[plugins]]
id = "sandbox-worktree"
source = "{}"
role = "host"

[[plugins]]
id = "budget-default"
source = "{}"
role = "host"
"#,
            ws_root.join("plugins/runner-cli").display(),
            ws_root.join("plugins/sandbox-worktree").display(),
            ws_root.join("plugins/budget-default").display(),
        ),
    )
    .unwrap();

    materialize_plugins(
        &repo,
        &BootstrapOptions {
            cache_dir: Some(tmp.path().join("cache")),
            ..Default::default()
        },
    )
    .unwrap();

    let daemon = Daemon::new_in_memory().await.unwrap();
    let repo_str = mount_and_approve_all(&daemon, &repo, "runner-cli").await;
    assert!(daemon.handle_request(RpcRequest::new(4,"command.run",json!({"path":repo_str,"command":"runner.run","args":{"run_id":"rogue","workspace":repo_str,"runner_cmd":["true"],"objective":"test"}}))).await.error.is_some());

    // 1. Security checks: caller-supplied `runner_cmd` and public `command.run` on `sandbox.exec` are rejected.
    let bad_argv = daemon
        .handle_request(RpcRequest::new(
            5,
            "agent.start",
            json!({ "path": repo_str, "objective": "x", "runner_cmd": ["id"] }),
        ))
        .await;
    assert!(bad_argv.error.is_some());

    let bad_cmd = daemon
        .handle_request(RpcRequest::new(
            6,
            "command.run",
            json!({ "path": repo_str, "command": "sandbox.exec", "args": {} }),
        ))
        .await;
    assert!(bad_cmd.error.is_some());

    // 2. Test A: `blocked` -> `agent.approve` -> bwrap-confined repair + new file in diff + idempotency.
    let start_a = daemon
        .handle_request(RpcRequest::new(
            10,
            "agent.start",
            json!({
                "path": repo_str,
                "objective": "fix",
                "idempotency_key": "fix-1",
                "require_approval": true,
            }),
        ))
        .await
        .result
        .unwrap();
    let run_a_id = start_a["run_id"].as_str().unwrap().to_string();
    assert_eq!(start_a["status"], "blocked");

    let dup_a = daemon
        .handle_request(RpcRequest::new(
            11,
            "agent.start",
            json!({ "path": repo_str, "objective": "fix", "idempotency_key": "fix-1" }),
        ))
        .await
        .result
        .unwrap();
    assert_eq!(dup_a["deduplicated"], true);
    assert_eq!(dup_a["run_id"], run_a_id);

    let approved = daemon
        .handle_request(RpcRequest::new(
            12,
            "agent.approve",
            json!({ "path": repo_str, "run_id": run_a_id }),
        ))
        .await
        .result
        .unwrap();
    assert_eq!(approved["status"], "running");

    let res_a = poll_until_terminal(&daemon, &repo_str, &run_a_id).await;
    assert_eq!(res_a["status"], "completed", "res_a: {res_a}");
    let learned = daemon
        .handle_request(RpcRequest::new(
            1,
            "learning.inspect",
            json!({"path":repo_str}),
        ))
        .await
        .result
        .unwrap();
    assert_eq!(learned["evidence"][0]["origin"], "runner");
    assert_eq!(learned["evidence"][0]["action"], "temporary.script");
    assert_eq!(learned["evidence"][0]["variant"], "python");
    assert_eq!(learned["evidence"][0]["outcome"], "ok");
    assert!(!learned.to_string().contains("math_util"));
    let changed = res_a["changed_files"].as_array().unwrap();
    assert!(changed.contains(&json!("math_util.py")));
    assert!(changed.contains(&json!("notes.txt")));
    let diff = res_a["diff"].as_str().unwrap();
    assert!(diff.contains("+    return a + b"));
    assert!(
        diff.contains("+repaired add()"),
        "untracked new file must appear in diff"
    );
    assert_eq!(res_a["verification"][0]["exit_code"], 0);
    assert_eq!(res_a["usage"], "unknown");
    // Original repo untouched.
    assert!(
        std::fs::read_to_string(repo.join("math_util.py"))
            .unwrap()
            .contains("a - b")
    );
    assert!(!repo.join("notes.txt").exists());

    // 3. Test B: `blocked` -> `agent.deny` -> `cancelled`.
    let start_deny = daemon
        .handle_request(RpcRequest::new(
            15,
            "agent.start",
            json!({ "path": repo_str, "objective": "fix", "require_approval": true }),
        ))
        .await
        .result
        .unwrap();
    let deny_id = start_deny["run_id"].as_str().unwrap().to_string();
    let denied = daemon
        .handle_request(RpcRequest::new(
            16,
            "agent.deny",
            json!({ "path": repo_str, "run_id": deny_id, "reason": "not now" }),
        ))
        .await
        .result
        .unwrap();
    assert_eq!(denied["status"], "cancelled");

    // 4. Test C: Lying runner fails host verification.
    let start_lie = daemon
        .handle_request(RpcRequest::new(
            20,
            "agent.start",
            json!({ "path": repo_str, "objective": "lie" }),
        ))
        .await
        .result
        .unwrap();
    let res_lie =
        poll_until_terminal(&daemon, &repo_str, start_lie["run_id"].as_str().unwrap()).await;
    assert_eq!(res_lie["status"], "failed");

    // 5. Test D: Tampering with protected test file fails host verification.
    let start_tamper = daemon
        .handle_request(RpcRequest::new(
            25,
            "agent.start",
            json!({ "path": repo_str, "objective": "tamper_test" }),
        ))
        .await
        .result
        .unwrap();
    let res_tamper =
        poll_until_terminal(&daemon, &repo_str, start_tamper["run_id"].as_str().unwrap()).await;
    assert_eq!(res_tamper["status"], "failed");
    assert!(
        res_tamper["error"]
            .as_str()
            .unwrap_or("")
            .contains("protected path")
    );

    // 5b. Test D2: Attempted `.git/config` fsmonitor escape + test edit inside workspace is caught!
    let start_esc = daemon
        .handle_request(RpcRequest::new(
            26,
            "agent.start",
            json!({ "path": repo_str, "objective": "git_escape_attempt" }),
        ))
        .await
        .result
        .unwrap();
    let res_esc =
        poll_until_terminal(&daemon, &repo_str, start_esc["run_id"].as_str().unwrap()).await;
    assert_eq!(
        res_esc["status"], "failed",
        "git escape attempt must fail: {res_esc}"
    );
    assert!(
        res_esc["error"]
            .as_str()
            .unwrap_or("")
            .contains("protected path")
    );
    assert!(!std::path::Path::new("/tmp/pwned-fsmonitor").exists());

    // 6. Test E: Concurrent cancellation kills bwrap PID namespace + grandchild promptly.
    let cancel_started = Instant::now();
    let start_c = daemon
        .handle_request(RpcRequest::new(
            30,
            "agent.start",
            json!({ "path": repo_str, "objective": "sleep_grandchild" }),
        ))
        .await
        .result
        .unwrap();
    let run_c_id = start_c["run_id"].as_str().unwrap().to_string();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let _ = daemon
        .handle_request(RpcRequest::new(
            31,
            "agent.cancel",
            json!({ "path": repo_str, "run_id": run_c_id }),
        ))
        .await
        .result
        .unwrap();
    let res_c = poll_until_terminal(&daemon, &repo_str, &run_c_id).await;
    assert_eq!(res_c["status"], "cancelled");
    assert!(cancel_started.elapsed() < Duration::from_secs(5));

    daemon.shutdown_all().await;
}
