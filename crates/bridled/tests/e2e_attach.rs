use bridle_rpc::call_daemon;
use bridled::server::{Daemon, serve};
use serde_json::json;
use std::{fs, time::Duration};

#[tokio::test]
async fn direct_start_preserves_existing_files_and_listeners() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("service.sock");
    fs::write(&sock, "keep").unwrap();
    for live in [false, true] {
        let _listener = live.then(|| std::os::unix::net::UnixListener::bind(&sock).unwrap());
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            serve(Daemon::new_in_memory().await.unwrap(), &sock),
        )
        .await;
        assert!(matches!(result, Ok(Err(_))));
        if !live {
            assert_eq!(fs::read_to_string(&sock).unwrap(), "keep");
            fs::remove_file(&sock).unwrap();
        } else {
            std::os::unix::net::UnixStream::connect(&sock).unwrap();
        }
    }
}

#[tokio::test]
async fn replay_is_ordered_scoped_and_resets_on_eviction() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = Daemon::new_in_memory().await.unwrap();
    let rpc = |method: &'static str, params| {
        daemon.handle_request(bridle_rpc::RpcRequest::new(1, method, params))
    };
    let path = tmp.path().join("songs");
    let other = tmp.path().join("other");
    for dir in [&path, &other] {
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("bridle.toml"), "[project]\nname='fixture'\n").unwrap();
        rpc("project.attach", json!({"path":dir}))
            .await
            .result
            .unwrap();
    }
    let alias = tmp.path().join("link");
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    let init = rpc("project.attach", json!({"path":path}))
        .await
        .result
        .unwrap();
    let resume = json!({"path":path,"session_id":init["session_id"],"cursor":init["cursor"]});
    let emit = |dir: &std::path::Path, n: u64| {
        rpc(
            "events.emit",
            json!({"topic":"fixture.note","payload":{"project_path":dir,"n":n}}),
        )
    };
    for (n, dir) in [&alias, &other, &path].into_iter().enumerate() {
        emit(dir, n as u64).await.result.unwrap();
        tokio::task::yield_now().await;
    }
    let got = rpc("project.attach", resume.clone()).await.result.unwrap();
    let notes: Vec<_> = got["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["topic"] == "fixture.note")
        .map(|e| e["payload"]["n"].as_u64().unwrap())
        .collect();
    assert_eq!(notes, [0, 2]);
    for i in 0..1001 {
        emit(&other, i).await.result.unwrap();
        tokio::task::yield_now().await;
    }
    let gap = rpc("project.attach", resume.clone()).await.result.unwrap();
    assert_eq!(gap["reset"], true);
    assert_eq!(gap["events"], json!([]));
    assert!(gap["snapshot"].is_object());
    daemon.shutdown_all().await;
    assert!(rpc("project.attach", resume).await.error.is_some());
}

#[tokio::test]
async fn concurrent_aliases_share_a_session_and_reconnect_keeps_the_task() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("songs");
    let alias = tmp.path().join("alias");
    fs::create_dir(&path).unwrap();
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    fs::write(path.join("bridle.toml"), "[project]\nname='songs'\n").unwrap();
    let sock = tmp.path().join("daemon.sock");
    let server = tokio::spawn(serve(Daemon::new_in_memory().await.unwrap(), sock.clone()));
    tokio::time::timeout(Duration::from_secs(3), async {
        while !sock.exists() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let (a, b) = tokio::join!(
        call_daemon(&sock, "project.attach", json!({"path":path})),
        call_daemon(&sock, "project.attach", json!({"path":alias}))
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert!(a["session_id"].is_string() && a["cursor"].is_u64());
    assert_eq!(a["session_id"], b["session_id"]);
    assert_ne!(a["client_id"], b["client_id"]);
    assert_ne!(a["created"], b["created"]);
    let task = call_daemon(
        &sock,
        "process.start",
        json!({"path":path,"name":"practice","program":"sleep","args":["30"]}),
    )
    .await
    .unwrap();
    assert!(task["pid"].is_number());
    for cursor in [a["cursor"].clone(), json!(u64::MAX)] {
        let next = call_daemon(
            &sock,
            "project.attach",
            json!({"path":alias,"session_id":a["session_id"],"cursor":cursor}),
        )
        .await
        .unwrap();
        assert_eq!(next["session_id"], a["session_id"]);
        assert_eq!(next["reset"], cursor == json!(u64::MAX));
        let tasks = next["snapshot"]["processes"].as_array().unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0]["pid"], task["pid"]);
    }
    call_daemon(&sock, "project.mount", json!({"path":path}))
        .await
        .unwrap();
    let fresh = call_daemon(
        &sock,
        "project.attach",
        json!({"path":path,"session_id":a["session_id"],"cursor":0}),
    )
    .await
    .unwrap();
    assert_ne!(fresh["session_id"], a["session_id"]);
    assert_eq!(fresh["reset"], true);
    assert_eq!(fresh["snapshot"]["processes"], json!([]));
    call_daemon(&sock, "daemon.shutdown", json!({}))
        .await
        .unwrap();
    server.await.unwrap().unwrap();
}
