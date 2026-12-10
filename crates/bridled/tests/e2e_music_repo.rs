use std::path::PathBuf;
use std::time::Duration;

use bridle_rpc::call_daemon;
use bridled::server::{Daemon, serve};
use serde_json::json;
use tempfile::tempdir;

#[tokio::test]
async fn end_to_end_music_repo_over_unix_socket() {
    let tmp = tempdir().unwrap();
    let sock = tmp.path().join("bridle.sock");
    let project_dir = tmp.path().join("my-songs");
    std::fs::create_dir_all(project_dir.join(".bridle")).unwrap();

    // Point bridle.toml at the repo's reference plugins/song-to-html directory.
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let song_plugin_dir = workspace_root.join("plugins/song-to-html");

    let bridle_toml = format!(
        r#"[project]
name = "my-songs"
default_surface = "cli"

[[plugins]]
id = "song-to-html"
source = "{}"
enabled = true
"#,
        song_plugin_dir.display()
    );
    std::fs::write(project_dir.join(".bridle/bridle.toml"), bridle_toml).unwrap();

    let song_file = project_dir.join("sunrise.txt");
    std::fs::write(
        &song_file,
        "[Verse 1]\n[C]Morning light over the [G]hills\n\n[Chorus]\n[Am]Ride on with a gentle [F]hand\n",
    )
    .unwrap();

    // Start bridled on a temp Unix socket.
    let daemon = Daemon::new_in_memory().await.unwrap();
    let sock_for_server = sock.clone();
    let server_task = tokio::spawn(async move {
        serve(daemon, sock_for_server).await.unwrap();
    });

    // Wait briefly for socket to bind.
    for _ in 0..20 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 1. Mount the music repo project.
    let mount_res = call_daemon(
        &sock,
        "project.mount",
        json!({ "path": project_dir.display().to_string() }),
    )
    .await
    .unwrap();
    assert_eq!(mount_res["project"], "my-songs");
    assert_eq!(mount_res["plugins"][0]["status"], "active");

    // 2. Render the song file via song.render.
    let render_res = call_daemon(
        &sock,
        "command.run",
        json!({
            "path": project_dir.display().to_string(),
            "command": "song.render",
            "args": { "file": song_file.display().to_string(), "theme": "dark" }
        }),
    )
    .await
    .unwrap();
    let html = render_res["html"].as_str().unwrap();
    assert!(html.contains("<h1>sunrise</h1>"));
    assert!(html.contains("<h2>Verse 1</h2>"));
    assert!(html.contains("<span class=\"chord\">C</span>Morning light"));

    // 3. Check daemon.status reports the mounted project and active plugin.
    let status = call_daemon(&sock, "daemon.status", json!({})).await.unwrap();
    assert_eq!(status["mounted_projects"][0]["name"], "my-songs");

    // 4. Compact turns into embedded libSQL synopsis and search via vector + FTS5.
    let compact = call_daemon(
        &sock,
        "memory.compact",
        json!({ "path": project_dir.display().to_string(), "limit": 10 }),
    )
    .await
    .unwrap();
    assert_eq!(compact["compacted"]["turns_compacted"], 1);

    let search = call_daemon(
        &sock,
        "memory.search",
        json!({ "path": project_dir.display().to_string(), "query": "sunrise song render", "mode": "vector" }),
    )
    .await
    .unwrap();
    assert_eq!(search["hits"].as_array().unwrap().len(), 1);

    // 5. Route an input via the offline-first ModelRouter.
    let route = call_daemon(
        &sock,
        "intel.route",
        json!({ "input": "transpose music chords" }),
    )
    .await
    .unwrap();
    assert_eq!(route["task_type"], "music");

    // 6. Start, list, and stop a supervised background process.
    let started = call_daemon(
        &sock,
        "process.start",
        json!({
            "path": project_dir.display().to_string(),
            "name": "watcher",
            "program": "python3",
            "args": ["-c", "import time; time.sleep(30)"]
        }),
    )
    .await
    .unwrap();
    assert_eq!(started["running"], true);

    let plist = call_daemon(
        &sock,
        "process.list",
        json!({ "path": project_dir.display().to_string() }),
    )
    .await
    .unwrap();
    assert_eq!(plist["processes"].as_array().unwrap().len(), 1);

    let stopped = call_daemon(
        &sock,
        "process.stop",
        json!({ "path": project_dir.display().to_string(), "name": "watcher" }),
    )
    .await
    .unwrap();
    assert_eq!(stopped["stopped"], true);

    // 7. Unmount and shut down cleanly.
    let unmount = call_daemon(
        &sock,
        "project.unmount",
        json!({ "path": project_dir.display().to_string() }),
    )
    .await
    .unwrap();
    assert_eq!(unmount["unmounted"], "my-songs");

    let _ = call_daemon(&sock, "daemon.shutdown", json!({})).await.unwrap();
    server_task.await.unwrap();
}
