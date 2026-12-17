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

#[tokio::test]
async fn m4_e2e_agent_run_repair_verify_lie_rejection_and_cancel() {
    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("fixture-repo");
    std::fs::create_dir_all(&repo).unwrap();

    // 1. Create disposable git fixture with a known defect + failing unittest.
    std::fs::write(repo.join("math_util.py"), "def add(a, b):\n    return a - b\n").unwrap();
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

    let git_init = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(git_init.success());
    let _ = Command::new("git")
        .args(["config", "user.email", "test@bridleos.local"])
        .current_dir(&repo)
        .status();
    let _ = Command::new("git")
        .args(["config", "user.name", "BridleOS Test"])
        .current_dir(&repo)
        .status();
    let _ = Command::new("git")
        .args(["add", "math_util.py", "test_math.py"])
        .current_dir(&repo)
        .status();
    let git_commit = Command::new("git")
        .args(["commit", "-q", "-m", "initial defective commit"])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(git_commit.success());

    // 2. Write bridle.toml pointing to sandbox-worktree, budget-default, and runner-cli.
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
    let repo_str = std::fs::canonicalize(&repo).unwrap().display().to_string();

    // 3. Mount and approve host providers -> `runner-cli` automatically unstrands and can be approved!
    let _ = daemon
        .handle_request(RpcRequest::new(1, "project.mount", json!({ "path": repo_str })))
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
        ("runner-cli", json!(["process.spawn"])),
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

    // 4. Test A: Successful repair + independent verification + idempotency deduplication.
    let fix_script = "open('math_util.py', 'w').write('def add(a, b):\\n    return a + b\\n'); print('Fixed add()')";
    let start_a = daemon
        .handle_request(RpcRequest::new(
            10,
            "agent.start",
            json!({
                "path": repo_str,
                "objective": "Fix add() in math_util.py",
                "idempotency_key": "fix-1",
                "runner_cmd": ["python3", "-c", fix_script],
                "verify_cmd": ["python3", "-m", "unittest", "test_math.py"],
            }),
        ))
        .await
        .result
        .unwrap();
    let run_a_id = start_a["run_id"].as_str().unwrap().to_string();
    assert_eq!(start_a["deduplicated"], false);

    // Duplicate start with same idempotency_key must deduplicate.
    let dup_a = daemon
        .handle_request(RpcRequest::new(
            11,
            "agent.start",
            json!({
                "path": repo_str,
                "objective": "Fix add() in math_util.py",
                "idempotency_key": "fix-1",
                "runner_cmd": ["python3", "-c", fix_script],
            }),
        ))
        .await
        .result
        .unwrap();
    assert_eq!(dup_a["deduplicated"], true);
    assert_eq!(dup_a["run_id"], run_a_id);

    let res_a = poll_until_terminal(&daemon, &repo_str, &run_a_id).await;
    assert_eq!(res_a["status"], "completed", "res_a: {res_a}");
    assert_eq!(res_a["changed_files"], json!(["math_util.py"]));
    assert!(res_a["diff"].as_str().unwrap().contains("+    return a + b"));
    assert_eq!(res_a["verification"][0]["exit_code"], 0);
    assert_eq!(res_a["usage"], "unknown");
    // Original repo working tree must remain untouched!
    assert!(
        std::fs::read_to_string(repo.join("math_util.py"))
            .unwrap()
            .contains("a - b")
    );

    let ev_a = daemon
        .handle_request(RpcRequest::new(
            12,
            "agent.events",
            json!({ "path": repo_str, "run_id": run_a_id }),
        ))
        .await
        .result
        .unwrap();
    let events = ev_a["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["kind"], "run.started");
    assert_eq!(events[1]["kind"], "run.finished");

    // 5. Test B: Runner claims success (exit 0) without fixing the bug -> host verification MUST fail it!
    let start_b = daemon
        .handle_request(RpcRequest::new(
            20,
            "agent.start",
            json!({
                "path": repo_str,
                "objective": "Fix add()",
                "runner_cmd": ["python3", "-c", "print('All tests pass!')"],
                "verify_cmd": ["python3", "-m", "unittest", "test_math.py"],
            }),
        ))
        .await
        .result
        .unwrap();
    let run_b_id = start_b["run_id"].as_str().unwrap().to_string();
    let res_b = poll_until_terminal(&daemon, &repo_str, &run_b_id).await;
    assert_eq!(res_b["status"], "failed", "lying runner must not complete");
    assert_ne!(res_b["verification"][0]["exit_code"], 0);

    // 6. Test C: Concurrent cancellation interrupts a long-running runner immediately!
    let cancel_started = Instant::now();
    let start_c = daemon
        .handle_request(RpcRequest::new(
            30,
            "agent.start",
            json!({
                "path": repo_str,
                "objective": "Sleep forever",
                "runner_cmd": ["python3", "-c", "import time; time.sleep(30)"],
            }),
        ))
        .await
        .result
        .unwrap();
    let run_c_id = start_c["run_id"].as_str().unwrap().to_string();
    tokio::time::sleep(Duration::from_millis(120)).await;

    let cancel_ack = daemon
        .handle_request(RpcRequest::new(
            31,
            "agent.cancel",
            json!({ "path": repo_str, "run_id": run_c_id }),
        ))
        .await
        .result
        .unwrap();
    assert_eq!(cancel_ack["cancelling"], true);

    let res_c = poll_until_terminal(&daemon, &repo_str, &run_c_id).await;
    assert_eq!(res_c["status"], "cancelled");
    assert!(
        cancel_started.elapsed() < Duration::from_secs(5),
        "cancellation must interrupt runner promptly"
    );

    daemon.shutdown_all().await;
}
