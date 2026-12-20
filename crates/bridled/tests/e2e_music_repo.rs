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

    // Copy the reference plugins/song-to-html directory into tmp so mutation tests never touch repo files.
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let repo_song_plugin = workspace_root.join("plugins/song-to-html");
    let song_plugin_dir = tmp.path().join("song-to-html");
    let (song_files, _) = bridle_plugin::bundle_plugin_dir(&repo_song_plugin).unwrap();
    bridle_plugin::restore_plugin_files(&song_plugin_dir, &song_files).unwrap();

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

    // 1. Mount the music repo project (unsandboxed stdio plugin requires first-run approval).
    let mount_res = call_daemon(
        &sock,
        "project.mount",
        json!({ "path": project_dir.display().to_string() }),
    )
    .await
    .unwrap();
    assert_eq!(mount_res["project"], "my-songs");
    assert_eq!(mount_res["plugins"][0]["status"], "pending_approval");

    let approve_res = call_daemon(
        &sock,
        "plugin.approve",
        json!({
            "path": project_dir.display().to_string(),
            "plugin_id": "song-to-html",
            "capabilities": ["process.spawn"],
        }),
    )
    .await
    .unwrap();
    assert_eq!(approve_res["status"], "active");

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
    let status = call_daemon(&sock, "daemon.status", json!({}))
        .await
        .unwrap();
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

    // 7. Phase 4: inspect plugin, reject broken atomic mutation, predict shadow trace, export JSONL, check rhythm.
    let inspected = call_daemon(
        &sock,
        "plugin.inspect",
        json!({ "path": project_dir.display().to_string(), "plugin_id": "song-to-html" }),
    )
    .await
    .unwrap();
    assert_eq!(inspected["plugin_id"], "song-to-html");
    assert!(
        inspected["files"]["main.py"]
            .as_str()
            .unwrap()
            .contains("render_song_html")
    );

    // Mutating an unsandboxed stdio plugin must NOT execute the new code before user approval.
    let bad_mutate = call_daemon(
        &sock,
        "plugin.mutate",
        json!({
            "path": project_dir.display().to_string(),
            "plugin_id": "song-to-html",
            "files": { "main.py": "broken syntax (((" }
        }),
    )
    .await
    .unwrap();
    assert_eq!(bad_mutate["status"], "pending_approval");

    let inspect = || call_daemon(&sock, "learning.inspect", json!({"path":project_dir}));
    let first = inspect().await.unwrap();
    assert!(!first.to_string().contains("sunrise"));
    assert!(!first.to_string().contains("sleep"));
    let process = &first["evidence"][0];
    assert_eq!(process["origin"], "process");
    assert_eq!(process["intent"], "spawn");
    assert_eq!(process["action"], "temporary.script");
    assert_eq!(process["variant"], "python");
    let row = &first["evidence"][1];
    assert_eq!(row["action"], "song.render");
    assert_eq!(row["outcome"], "ok");
    assert_eq!(row["feedback"], "pending");
    assert!(row["prediction"].is_null());
    assert_eq!(
        call_daemon(&sock, "trace.export", json!({"path":project_dir}))
            .await
            .unwrap()["exported_traces"],
        0
    );
    call_daemon(
        &sock,
        "trace.feedback",
        json!({"path":project_dir,"trace_id":row["trace_id"],"feedback":"accepted"}),
    )
    .await
    .unwrap();
    let pred = call_daemon(
        &sock,
        "trace.predict",
        json!({ "path": project_dir.display().to_string(), "input": "song.render sunrise" }),
    )
    .await
    .unwrap();
    assert_eq!(pred["prediction"]["command"], "song.render");

    let exported = call_daemon(
        &sock,
        "trace.export",
        json!({ "path": project_dir.display().to_string() }),
    )
    .await
    .unwrap();
    assert_eq!(exported["exported_traces"], 1);

    let rhythm = call_daemon(
        &sock,
        "rhythm.summary",
        json!({ "path": project_dir.display().to_string() }),
    )
    .await
    .unwrap();
    assert_eq!(rhythm["top_commands"][0]["command"], "song.render");
    call_daemon(&sock, "learning.delete", json!({"path":project_dir}))
        .await
        .unwrap();
    assert_eq!(
        call_daemon(
            &sock,
            "memory.search",
            json!({"path":project_dir,"query":"song","mode":"vector"})
        )
        .await
        .unwrap()["hits"],
        json!([])
    );

    assert_eq!(
        call_daemon(
            &sock,
            "memory.search",
            json!({"path":project_dir,"query":"song","mode":"fts"})
        )
        .await
        .unwrap()["hits"],
        json!([])
    );
    // 8. Unmount and shut down cleanly.
    let unmount = call_daemon(
        &sock,
        "project.unmount",
        json!({ "path": project_dir.display().to_string() }),
    )
    .await
    .unwrap();
    assert_eq!(unmount["unmounted"], "my-songs");

    let _ = call_daemon(&sock, "daemon.shutdown", json!({}))
        .await
        .unwrap();
    server_task.await.unwrap();
}
