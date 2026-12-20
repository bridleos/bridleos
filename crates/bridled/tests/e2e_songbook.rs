#[path = "support/songbook.rs"]
mod songbook;
use bridle_rpc::call_daemon;
use serde_json::{Value, json};
use songbook::Songbook;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

impl Songbook {
    async fn start_preview(&self, goal: &str) -> Value {
        let c = call_daemon(
            &self.socket,
            "context.current",
            json!({"path":self.project}),
        )
        .await
        .unwrap();
        let mut target = json!({"client":c["client"],"revision":c["revision"]});
        if goal == "expire" {
            target["ttl_seconds"] = json!(4);
        }
        let r = call_daemon(
            &self.socket,
            "agent.start",
            json!({
                "path":self.project,"objective":goal,"bridge":target
            }),
        )
        .await
        .unwrap();
        json!({"path":self.project,"run_id":r["run_id"]})
    }

    async fn finish(&self, run: &Value, expected: &str) -> Value {
        for _ in 0..2000 {
            let r = call_daemon(&self.socket, "agent.result", run.clone())
                .await
                .unwrap();
            if r["status"] != "running" {
                let trace = call_daemon(&self.socket, "agent.events", run.clone())
                    .await
                    .unwrap();
                assert_eq!(r["status"], expected, "{trace}");
                assert!(!trace.to_string().contains("Unsaved"));
                assert!(!trace.to_string().contains("[Am]Draft"));
                return r;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("run hung");
    }
}

#[tokio::test]
#[ignore = "requires Node, Playwright, Chromium and bwrap"]
async fn browser_scoped_preview() {
    preview(false).await;
}

#[tokio::test]
#[ignore = "also requires BRIDLE_LIVE_CLAUDE=synthetic-songbook"]
async fn live_claude() {
    if std::env::var("BRIDLE_LIVE_CLAUDE").as_deref() != Ok("synthetic-songbook") {
        eprintln!("skipping live provider: no explicit consent");
        return;
    }
    preview(true).await;
}

const GOAL: &str = "Show this chart in dark mode";
async fn request(s: &Songbook) -> Value {
    let c = call_daemon(&s.socket, "context.current", json!({"path":s.project}))
        .await
        .unwrap();
    let r = call_daemon(&s.socket,"agent.start",json!({"path":s.project,"provider":"agent-claude-code","objective":GOAL,
        "bridge":{"client":c["client"],"revision":c["revision"],"tools":["context.current","song.preview"]}})).await.unwrap();
    assert_eq!(r["status"], "blocked");
    json!({"path":s.project,"run_id":r["run_id"]})
}

#[tokio::test]
async fn claude_requires_separate_disclosure_consent() {
    // Run the complete negative path in another process. Never change HOME
    // beneath concurrent tests or use real credentials for a rejection test.
    if std::env::var_os("BRIDLE_EMPTY_TEST_HOME").is_none() {
        let home = tempfile::tempdir().unwrap();
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .env("HOME", home.path())
                .env("BRIDLE_EMPTY_TEST_HOME", home.path())
                .args([
                    "--exact",
                    "claude_requires_separate_disclosure_consent",
                    "--nocapture"
                ])
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    assert_eq!(
        std::env::var_os("HOME"),
        std::env::var_os("BRIDLE_EMPTY_TEST_HOME")
    );
    assert!(
        !std::path::PathBuf::from(std::env::var_os("HOME").unwrap())
            .join(".claude")
            .exists()
    );
    let s = Songbook::with_provider(true, "agent-claude-code").await;
    assert_eq!(web(&s, "songbook.open", json!({})).await.0, 200);
    assert_eq!(
        web(
            &s,
            "context.publish",
            json!({"client":"owner","revision":0,"selection":"Dawn.txt","dirty":true})
        )
        .await
        .0,
        200
    );
    let run = request(&s).await;
    assert!(
        call_daemon(&s.socket, "agent.approve", run.clone())
            .await
            .is_err()
    );
    let mut wrong = run.clone();
    wrong["consent"] = json!({"destination":"Anthropic Claude","data":["objective","selection metadata","preview status"],"objective":GOAL,"selection":"Dusk.txt"});
    assert!(
        call_daemon(&s.socket, "agent.approve", wrong)
            .await
            .is_err()
    );
    call_daemon(&s.socket, "agent.deny", run.clone())
        .await
        .unwrap();
    s.finish(&run, "cancelled").await;
    let missing = request(&s).await;
    let mut consent = missing.clone();
    consent["consent"] = json!({"destination":"Anthropic Claude","data":["objective","selection metadata","preview status"],"objective":GOAL,"selection":"Dawn.txt"});
    call_daemon(&s.socket, "agent.approve", consent.clone())
        .await
        .unwrap();
    let blocked = s.finish(&missing, "provider_blocked").await;
    assert!(
        blocked["error"]
            .as_str()
            .unwrap()
            .contains("subscription unavailable")
    );
    assert!(
        call_daemon(&s.socket, "agent.approve", consent)
            .await
            .is_err()
    );
    assert!(call_daemon(&s.socket, "agent.deny", missing).await.is_err());
    let stale = request(&s).await;
    assert_eq!(
        web(
            &s,
            "context.publish",
            json!({"client":"owner","revision":1,"selection":"Dusk.txt","dirty":false})
        )
        .await
        .0,
        200
    );
    let mut approval = stale.clone();
    approval["consent"] = json!({"destination":"Anthropic Claude","data":["objective","selection metadata","preview status"],"objective":GOAL,"selection":"Dawn.txt"});
    assert!(
        call_daemon(&s.socket, "agent.approve", approval)
            .await
            .is_err()
    );
    s.finish(&stale, "cancelled").await;
}

async fn preview(live: bool) {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let s = Songbook::with_provider(
        true,
        if live {
            "agent-claude-code"
        } else {
            "runner-cli"
        },
    )
    .await;
    let mut child = tokio::process::Command::new("node")
        .args(["tests/support/songbook.cjs", "bridge"])
        .env("SONGBOOK_URL", s.api["url"].as_str().unwrap())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("ready"));
    let run = if live {
        let run = request(&s).await;
        let mut approval = run.clone();
        approval["consent"] = json!({"destination":"Anthropic Claude","data":["objective","selection metadata","preview status"],"objective":GOAL,"selection":"Dawn.txt"});
        call_daemon(&s.socket, "agent.approve", approval)
            .await
            .unwrap();
        run
    } else {
        s.start_preview(GOAL).await
    };
    let result = s.finish(&run, "completed").await;
    assert_eq!(result["summary"], "preview acknowledged");
    if live {
        assert_eq!(result["verification"][0]["editor_ack"], true);
        assert_eq!(result["verification"][0]["theme"], "dark");
    } else {
        assert_eq!(result["verification"][0]["exit_code"], 0);
    }
    assert_eq!(result["changed_files"], json!([]));
    let history = call_daemon(&s.socket, "agent.events", run.clone())
        .await
        .unwrap();
    assert!(
        history["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "run.callback"
                && e["payload"]["tool"] == "song.preview"
                && e["payload"]["ok"] == true)
    );
    if live {
        let tools: Vec<_> = history["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "run.callback" && e["payload"]["ok"] == true)
            .map(|e| e["payload"]["tool"].clone())
            .collect();
        assert_eq!(tools, ["context.current", "song.preview"]);
        eprintln!("{history}");
    }
    assert!(child.wait().await.unwrap().success());
    assert_eq!(
        std::fs::read_to_string(s.project.join("charts/Dawn.txt")).unwrap(),
        "[C]Morning"
    );
}

#[tokio::test]
#[ignore = "requires Node, Playwright and Chromium"]
async fn browser_editor() {
    let s = Songbook::start().await;
    let status = tokio::process::Command::new("node")
        .arg("tests/support/songbook.cjs")
        .env("SONGBOOK_URL", s.api["url"].as_str().unwrap())
        .status()
        .await
        .unwrap();
    assert!(status.success());
    let current = call_daemon(&s.socket, "context.current", json!({"path":s.project}))
        .await
        .unwrap();
    assert_eq!(current["selection"], "Dawn.txt");
    assert_eq!(current["dirty"], true);
    assert_eq!(
        std::fs::read_to_string(s.project.join("charts/Dawn.txt")).unwrap(),
        "[C]Morning"
    );
}

async fn web(s: &Songbook, method: &str, params: Value) -> (u16, Value) {
    let addr = s.api["addr"].as_str().unwrap();
    let token = s.api["token"].as_str().unwrap();
    let body = json!({"method":method,"params":params}).to_string();
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(format!("POST /api/rpc HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    let (headers, data) = out.split_once("\r\n\r\n").unwrap();
    (
        headers[9..12].parse().unwrap(),
        serde_json::from_str(data).unwrap(),
    )
}

#[tokio::test]
async fn revoke_during_callback() {
    let s = Songbook::fixture(true).await;
    assert_eq!(web(&s, "songbook.open", json!({})).await.0, 200);
    let target = json!({"client":"owner","revision":1});
    assert_eq!(
        web(
            &s,
            "context.publish",
            json!({"client":"owner","revision":0,"selection":"Dawn.txt","dirty":true})
        )
        .await
        .0,
        200
    );
    let blocked = call_daemon(
        &s.socket,
        "agent.start",
        json!({"path":s.project,"objective":"late","bridge":target,"require_approval":true}),
    )
    .await
    .unwrap();
    assert_eq!(blocked["status"], "blocked");
    let narrow = call_daemon(
        &s.socket,
        "agent.start",
        json!({
            "path":s.project,"objective":"read-only","require_approval":true,
            "bridge":{"client":"owner","revision":1,"tools":["context.current"]}
        }),
    )
    .await
    .unwrap();
    let run = json!({"path":s.project,"run_id":narrow["run_id"]});
    assert_eq!(
        call_daemon(&s.socket, "agent.approve", run.clone())
            .await
            .unwrap()["status"],
        "running"
    );
    assert_eq!(s.finish(&run, "completed").await["summary"], "read-only");
    for tools in [json!(["agent.approve"]), json!([]), Value::Null] {
        let bad = json!({"path":s.project,"objective":"denied",
            "bridge":{"client":"owner","revision":1,"tools":tools}});
        assert!(
            call_daemon(&s.socket, "agent.start", bad).await.is_err(),
            "{tools}"
        );
    }
    for goal in ["cancel", "expire", "unavailable", "stale"] {
        let run = s.start_preview(goal).await;
        let mut ticket = Value::Null;
        for _ in 0..200 {
            let (_, reply) = web(&s, "preview.pending", target.clone()).await;
            if !reply["result"].is_null() {
                ticket = reply["result"]["ticket"].clone();
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(ticket.is_string(), "{goal}: no callback");
        let action = json!({"client":"owner","revision":1,"ticket":ticket,"text":"[Am]Draft"});
        assert_ne!(web(&s, "preview.applied", action.clone()).await.0, 200);
        assert_eq!(web(&s, "song.preview", action.clone()).await.0, 200);
        match goal {
            "cancel" => {
                assert_eq!(
                    call_daemon(&s.socket, "agent.cancel", run.clone())
                        .await
                        .unwrap()["cancelling"],
                    true
                );
                s.finish(&run, "cancelled").await;
            }
            "expire" => {
                let result = tokio::time::timeout(
                    std::time::Duration::from_secs(8),
                    s.finish(&run, "completed"),
                )
                .await
                .unwrap();
                assert_eq!(result["summary"], "channel closed");
            }
            "unavailable" => {
                assert_eq!(s.finish(&run, "completed").await["summary"], "no editor");
            }
            _ => {
                assert_eq!(
                    web(
                        &s,
                        "context.publish",
                        json!({"client":"owner","revision":1,"selection":"Dusk.txt","dirty":false})
                    )
                    .await
                    .0,
                    200
                );
                assert_eq!(
                    s.finish(&run, "completed").await["summary"],
                    "stale rejected"
                );
            }
        }
        assert_ne!(web(&s, "preview.applied", action.clone()).await.0, 200);
        assert_ne!(web(&s, "song.preview", action).await.0, 200);
    }
    assert!(
        call_daemon(
            &s.socket,
            "agent.approve",
            json!({"path":s.project,"run_id":blocked["run_id"]})
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("stale")
    );
    s.finish(
        &json!({"path":s.project,"run_id":blocked["run_id"]}),
        "cancelled",
    )
    .await;
    let events = call_daemon(&s.socket, "agent.events", run).await.unwrap();
    for kind in ["run.callback.attempt", "run.callback.denied"] {
        assert!(
            events["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["kind"] == kind)
        );
    }
    assert!(
        call_daemon(
            &s.socket,
            "agent.start",
            json!({"path":s.project,"objective":"late","bridge":target})
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn restricted_project_view() {
    let s = Songbook::start().await;
    assert!(
        call_daemon(
            &s.socket,
            "command.run",
            json!({"path":s.project,"command":"song.library"})
        )
        .await
        .is_err()
    );
    for method in [
        "command.run",
        "daemon.status",
        "agent.start",
        "plugin.approve",
    ] {
        assert_eq!(web(&s, method, json!({})).await.0, 403, "{method}");
    }
    std::os::unix::fs::symlink(
        s.other.join("charts/Dawn.txt"),
        s.project.join("charts/Private.txt"),
    )
    .unwrap();
    std::fs::write(s.project.join("charts/Broken.txt"), [0xff]).unwrap();
    std::fs::write(s.project.join("charts/Oversize.txt"), vec![b'a'; 65537]).unwrap();
    let (status, book) = web(&s, "songbook.open", json!({"path":s.other})).await;
    assert_eq!(status, 200, "{book}");
    assert_eq!(
        book["result"]["charts"],
        json!({"Dawn.txt":"[C]Morning","Dusk.txt":"[G]Night"})
    );
    let update = json!({"client":"browser-1","selection":"Dawn.txt","revision":0,"dirty":true,"path":s.other});
    let mut invalid = update.clone();
    invalid["selection"] = json!("../other/charts/Dawn.txt");
    assert_ne!(web(&s, "context.publish", invalid).await.0, 200);
    let (status, reply) = web(&s, "context.publish", update.clone()).await;
    assert_eq!(status, 200, "{reply}");
    let current = call_daemon(&s.socket, "context.current", json!({"path":s.project}))
        .await
        .unwrap();
    assert_eq!(
        current,
        json!({"client":"browser-1","view":"songbook.editor","selection":"Dawn.txt","revision":1,"dirty":true,"actions":["song.preview"]})
    );
    assert!(
        call_daemon(&s.socket, "context.current", json!({"path":s.other}))
            .await
            .unwrap()
            .is_null()
    );
    assert_ne!(web(&s, "context.publish", update).await.0, 200);
    let draft = json!({"revision":1,"text":"[Em]Unsaved"});
    let (_, preview) = web(&s, "song.preview", draft.clone()).await;
    assert!(
        preview["result"]["html"]
            .as_str()
            .unwrap()
            .contains("Em</span>Unsaved")
    );
    assert_eq!(
        web(
            &s,
            "context.publish",
            json!({"client":"browser-1","selection":"Dusk.txt","revision":1,"dirty":false})
        )
        .await
        .0,
        200
    );
    assert_ne!(web(&s, "song.preview", draft).await.0, 200);
    call_daemon(&s.socket, "api.stop", json!({"path":s.project}))
        .await
        .unwrap();
    assert!(
        call_daemon(&s.socket, "context.current", json!({"path":s.project}))
            .await
            .unwrap()
            .is_null()
    );
}
