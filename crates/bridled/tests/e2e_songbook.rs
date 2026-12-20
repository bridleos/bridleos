#[path = "support/songbook.rs"]
mod songbook;
use bridle_rpc::call_daemon;
use serde_json::{Value, json};
use songbook::Songbook;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
