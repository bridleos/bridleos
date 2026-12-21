//! Same synthetic chart and assertions for the lib-only peer and opt-in real trial.
use crate::songbook::Songbook;
use bridle_rpc::call_daemon;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, BufReader};

pub async fn preview(routed: bool) {
    let provider = if routed {
        "agent-router"
    } else {
        "agent-codex"
    };
    let s = Songbook::with_core(true, provider, false, !routed).await;
    let mut child = tokio::process::Command::new("node")
        .args(["tests/support/songbook.cjs", "bridge"])
        .env("SONGBOOK_URL", s.api["url"].as_str().unwrap())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("ready"));
    let c = call_daemon(&s.socket, "context.current", json!({"path":s.project}))
        .await
        .unwrap();
    let goal = "Show this chart in dark mode";
    let mut args = json!({"path":s.project,"objective":goal,"provider":provider,
    "bridge":{"client":c["client"],"revision":c["revision"],"tools":["context.current","song.preview"]}});
    if routed {
        args["cost_rank"] = json!({"agent-codex":1,"agent-claude-code":2});
    }
    let r = call_daemon(&s.socket, "agent.start", args).await.unwrap();
    assert_eq!(r["route"]["provider"], "agent-codex");
    if routed {
        assert_eq!(
            r["route"]["adapter_sha256"].as_str(),
            std::env::var("BRIDLE_TEST_CODEX_CORE_SHA256")
                .ok()
                .as_deref()
        );
    } else {
        assert_eq!(
            r["route"]["adapter_sha256"],
            std::env::var("BRIDLE_CODEX_CORE_SHA256").unwrap()
        );
    }
    assert_eq!(
        r["route"]["reason"],
        if routed { "cost" } else { "explicit" }
    );
    assert_eq!(r["status"], "blocked");
    let run = json!({"path":s.project,"run_id":r["run_id"]});
    let mut approval = run.clone();
    approval["consent"] = json!({"destination":"OpenAI Codex","data":["objective","selection metadata","preview status"],"objective":goal,"selection":"Dawn.txt"});
    call_daemon(&s.socket, "agent.approve", approval)
        .await
        .unwrap();
    for _ in 0..2000 {
        let result = call_daemon(&s.socket, "agent.result", run.clone())
            .await
            .unwrap();
        if result["status"] != "running" {
            #[cfg(test)]
            if let Ok(case) = std::env::var("BRIDLE_TEST_CORE_CASE") {
                assert!(routed);
                let expected = match case.as_str() {
                    "protocol" => "codex_callback",
                    // Core gives no specific classification for this HTML error.
                    "reject" => "codex_provider",
                    "model_not_found" => "codex_model_not_found",
                    "invalid_prompt" => "codex_invalid_prompt",
                    _ => panic!("unknown fixture case"),
                };
                assert_eq!(result["status"], "provider_blocked");
                assert_eq!(result["error"], expected);
                assert_eq!(result["verification"], json!([]));
                let trace = call_daemon(&s.socket, "agent.events", run).await.unwrap();
                assert!(!trace.to_string().contains("PRIVATE_CANARY"));
                assert!(!result.to_string().contains("PRIVATE_CANARY"));
                assert!(trace["events"].as_array().unwrap().iter().any(|e| e["kind"]
                    == "run.finished"
                    && e["payload"]["error"] == result["error"]));
                child.kill().await.unwrap();
                return;
            }
            assert_eq!(result["status"], "completed", "{result}");
            assert_eq!(
                result["verification"],
                json!([{"editor_ack":true,"theme":"dark"}])
            );
            assert_eq!(result["usage"], "unknown");
            let trace = call_daemon(&s.socket, "agent.events", run).await.unwrap();
            assert!(!trace.to_string().contains("Unsaved"));
            let calls: Vec<_> = trace["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["kind"] == "run.callback")
                .map(|e| e["payload"]["tool"].clone())
                .collect();
            assert_eq!(calls, ["context.current", "song.preview"]);
            assert!(child.wait().await.unwrap().success());
            assert_eq!(
                std::fs::read_to_string(s.project.join("charts/Dawn.txt")).unwrap(),
                "[C]Morning"
            );
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("preview timed out");
}
