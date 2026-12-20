use bridle_core::{Capability, Context};
use bridle_plugin::{PluginError, PluginManager, ReloadOutcome, Result};
use bridle_store::{GlobalStore, ProjectStore};
use serde_json::json;
use std::{fs, sync::Arc};

const EXAMPLE: &str = include_str!("../../../plugins/mcp-client/example.py");
const MANIFEST: &str = include_str!("../../../plugins/mcp-client/plugin.toml");
const ECHO: &str = "mcp:mcp-client:echo";

async fn manager(root: &Context) -> PluginManager {
    PluginManager::new(
        root.clone(),
        Arc::new(ProjectStore::open_in_memory().await.unwrap()),
        Arc::new(GlobalStore::open_in_memory().await.unwrap()),
        "/test",
    )
}

async fn activate(m: &PluginManager, id: &str, script: &str) -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(
        dir.path().join("plugin.toml"),
        MANIFEST.replace("mcp-client", id),
    )?;
    fs::write(dir.path().join("example.py"), script)?;
    let ReloadOutcome::PendingApproval { pending, .. } = m.mount_or_reload(dir.path()).await?
    else {
        panic!("expected approval")
    };
    assert_eq!(pending, [Capability::ProcessSpawn]);
    assert!(matches!(
        m.approve(id, &pending, "test").await?,
        ReloadOutcome::Active { .. }
    ));
    Ok(())
}

#[tokio::test]
async fn discovers_and_invokes_through_typed_catalog() {
    let m = manager(&Context::root()).await;
    activate(&m, "mcp-client", EXAMPLE).await.unwrap();
    let catalog = m.list_commands().await;
    assert_eq!(catalog.len(), 1);
    assert!(m.mcp_export_candidates().await.is_empty());
    assert_eq!(catalog[0].name, ECHO);
    assert_eq!(catalog[0].required_capabilities, [Capability::ProcessSpawn]);
    assert!(matches!(
        m.call_command(ECHO, json!({"text":42})).await,
        Err(PluginError::InvalidArguments { .. })
    ));
    assert!(m.call_command("echo", json!({"text":"raw"})).await.is_err());
    assert_eq!(
        m.call_command(ECHO, json!({"text":"hello"})).await.unwrap()["structuredContent"]["text"],
        "hello"
    );
    m.dispose_all().await;
}

#[tokio::test]
async fn rejects_duplicate_across_pages_without_replacing_live_tools() {
    let m = manager(&Context::root()).await;
    activate(&m, "mcp-client", EXAMPLE).await.unwrap();
    let duplicate = EXAMPLE.replace("result = {\"tools\": [tool]}", "result = {'tools':[tool]}\n        if 'cursor' not in request['params']: result['nextCursor']='page2'");
    assert!(matches!(
        activate(&m, "mcp-client", &duplicate).await,
        Err(PluginError::DuplicateCommand { .. })
    ));
    assert!(m.call_command(ECHO, json!({"text":"old"})).await.is_ok());
    m.dispose_all().await;
}

#[tokio::test]
async fn rejects_recursive_or_malformed_imports() {
    let m = manager(&Context::root()).await;
    for script in [
        EXAMPLE.replace("offline-example", "bridle"),
        EXAMPLE.replace("request[\"params\"][\"protocolVersion\"]", "'invalid'"),
        EXAMPLE.replace("echo", "mcp:other:foo"),
        EXAMPLE.replace("\"required\": [\"text\"]", "\"required\": 42"),
        EXAMPLE.replace("\"type\": \"object\"", "\"type\": \"string\""),
        EXAMPLE.replace("[tool]", "[tool], 'nextCursor':'repeated'"),
    ] {
        assert!(matches!(
            activate(&m, "mcp-client", &script).await,
            Err(PluginError::Protocol { .. })
        ));
        assert!(m.list_commands().await.is_empty());
    }
    assert!(
        bridle_plugin::PluginManifest::parse_str(&format!(
            "{MANIFEST}\n[[commands]]\nname='{ECHO}'"
        ))
        .is_err()
    );
}

#[tokio::test]
async fn replacement_and_parent_disposal_revoke_names() {
    let root = Context::root();
    let m = manager(&root).await;
    activate(&m, "mcp-client", EXAMPLE).await.unwrap();
    activate(&m, "other.v1", EXAMPLE).await.unwrap();
    assert_eq!(m.list_commands().await.len(), 2);
    activate(&m, "mcp-client", &EXAMPLE.replace("echo", "another"))
        .await
        .unwrap();
    assert!(matches!(
        m.call_command(ECHO, json!({"text":"old"})).await,
        Err(PluginError::NotFound(_))
    ));
    assert!(
        m.call_command("mcp:other.v1:echo", json!({"text":"ok"}))
            .await
            .is_ok()
    );
    root.dispose().await;
    assert!(m.list_commands().await.is_empty());
    assert!(matches!(
        m.call_command("mcp:mcp-client:another", json!({"text":"old"}))
            .await,
        Err(PluginError::NotFound(_))
    ));
}

#[tokio::test]
async fn service_and_catalog_honor_live_grants() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("global.db");
    let m = PluginManager::new(
        Context::root(),
        Arc::new(ProjectStore::open_in_memory().await.unwrap()),
        Arc::new(GlobalStore::open(&db).await.unwrap()),
        "/test",
    );
    let plugin = dir.path().join("plugin");
    fs::create_dir(&plugin).unwrap();
    fs::write(
        plugin.join("plugin.toml"),
        format!("{MANIFEST}\nprovide=['external']\n[capabilities]\nallow=['fs.write']"),
    )
    .unwrap();
    fs::write(plugin.join("example.py"), EXAMPLE).unwrap();
    assert!(matches!(
        m.mount_or_reload(&plugin).await.unwrap(),
        ReloadOutcome::PendingApproval { .. }
    ));
    assert!(m.list_commands().await.is_empty());
    m.approve(
        "mcp-client",
        &[Capability::ProcessSpawn, Capability::FsWrite],
        "test",
    )
    .await
    .unwrap();
    let args = json!({"text":"test"});
    m.call_service_command("external", ECHO, args.clone())
        .await
        .unwrap();
    // GlobalStore has no revoke API. Remove the grant in this isolated database.
    assert!(std::process::Command::new("python3").args(["-I","-c", "import sys,sqlite3; c=sqlite3.connect(sys.argv[1]); c.execute(\"DELETE FROM project_plugin_grants WHERE capability='fs.write'\"); c.commit() "]).arg(db).status().unwrap().success());
    for result in [
        m.call_command(ECHO, args.clone()).await,
        m.call_service_command("external", ECHO, args).await,
    ] {
        assert!(matches!(
            result,
            Err(PluginError::MissingCapability {
                capability: Capability::FsWrite,
                ..
            })
        ));
    }
    m.dispose_all().await;
    assert!(m.list_commands().await.is_empty());
}

#[tokio::test]
async fn export_filter_preserves_native_but_not_legacy_mcp_commands() {
    let m = manager(&Context::root()).await;
    let plugin = tempfile::tempdir().unwrap();
    fs::write(
        plugin.path().join("plugin.toml"),
        format!("{MANIFEST}\n[[commands]]\nname='echo'"),
    )
    .unwrap();
    fs::write(plugin.path().join("example.py"), EXAMPLE).unwrap();
    let server = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/mcp-server");
    for (dir, id) in [
        (plugin.path(), "mcp-client"),
        (server.as_path(), "mcp-server"),
    ] {
        let ReloadOutcome::PendingApproval { pending, .. } = m.mount_or_reload(dir).await.unwrap()
        else {
            panic!()
        };
        m.approve(id, &pending, "test").await.unwrap();
    }
    assert_eq!(m.list_commands().await.len(), 2);
    let export = m.mcp_export_candidates().await;
    assert_eq!(export.len(), 1);
    assert_eq!(export[0].name, "mcp.describe");
    assert!(
        m.call_command("echo", json!({"text":"legacy"}))
            .await
            .is_ok()
    );
    m.dispose_all().await;
}

#[tokio::test]
async fn receives_notifications_and_later_pages() {
    let m = manager(&Context::root()).await;
    let script = EXAMPLE.replace("result = {\"tools\": [tool]}", r#"print(json.dumps({'jsonrpc':'2.0','method':'notifications/message'}),flush=True)
        result = {'tools':[tool]} if request['params'].get('cursor') == 'next' else {'tools':[], 'nextCursor':'next'}"#);
    activate(&m, "mcp-client", &script).await.unwrap();
    assert_eq!(m.list_commands().await[0].name, ECHO);
    m.dispose_all().await;
}

#[tokio::test]
async fn malformed_exchange_retires_transport() {
    let m = manager(&Context::root()).await;
    let script = EXAMPLE.replace(
        "data = request",
        "print('x'*1100000,flush=True)\n        data = request",
    );
    let provider = tempfile::tempdir().unwrap();
    fs::write(
        provider.path().join("plugin.toml"),
        format!("{MANIFEST}\nprovide=['external']"),
    )
    .unwrap();
    fs::write(provider.path().join("example.py"), script).unwrap();
    m.mount_or_reload(provider.path()).await.unwrap();
    m.approve("mcp-client", &[Capability::ProcessSpawn], "test")
        .await
        .unwrap();
    assert_eq!(m.list_services().await.len(), 1);
    let args = json!({"text":"ok"});
    assert!(
        m.call_command(ECHO, args.clone())
            .await
            .unwrap_err()
            .to_string()
            .contains("oversized")
    );
    assert!(m.list_commands().await.is_empty());
    assert!(m.list_active().await.is_empty());
    assert!(m.list_services().await.is_empty());
    assert!(matches!(
        m.call_service_command("external", ECHO, json!({"text":"ok"}))
            .await,
        Err(PluginError::Core(bridle_core::KernelError::MissingService(
            _
        )))
    ));
    let dependent = tempfile::tempdir().unwrap();
    fs::write(
        dependent.path().join("plugin.toml"),
        format!(
            "{}\ninject=['external']",
            MANIFEST.replace("mcp-client", "dependent")
        ),
    )
    .unwrap();
    assert!(matches!(
        m.mount_or_reload(dependent.path()).await,
        Err(PluginError::Core(bridle_core::KernelError::MissingService(
            _
        )))
    ));
    assert!(matches!(
        m.call_command(ECHO, args).await,
        Err(PluginError::NotFound(_))
    ));
    assert!(matches!(
        m.reload("mcp-client").await.unwrap(),
        ReloadOutcome::Active { .. }
    ));
    assert_eq!(m.list_commands().await[0].name, ECHO);
    assert_eq!(m.list_services().await[0].service, "external");
    m.dispose_all().await;
}

#[tokio::test]
async fn responds_to_ping_and_preserves_tool_errors() {
    let m = manager(&Context::root()).await;
    let script = EXAMPLE
        .replace(
            "data = request",
            r#"print(json.dumps({'jsonrpc':'2.0','method':'ping','id':'abc'}),flush=True)
        assert json.loads(next(sys.stdin)) == {'jsonrpc':'2.0','result':{},'id':'abc'}
        data = request"#,
        )
        .replace("\"structuredContent\": data", "'isError':True");
    activate(&m, "mcp-client", &script).await.unwrap();
    assert_eq!(
        m.call_command(ECHO, json!({"text":"error"})).await.unwrap()["isError"],
        true
    );
    m.dispose_all().await;
}

#[tokio::test]
async fn disposal_during_call_is_not_reported_as_unexecuted() {
    let m = manager(&Context::root()).await;
    let tmp = tempfile::tempdir().unwrap();
    let started = tmp.path().join("started");
    let script = EXAMPLE.replace(
        "data = request",
        r#"import pathlib, time
        marker = pathlib.Path(request['params']['arguments']['text'])
        marker.touch()
        while marker.exists(): time.sleep(.005)
        data = request"#,
    );
    activate(&m, "mcp-client", &script).await.unwrap();
    let call = m.call_command(ECHO, json!({"text":started}));
    let dispose = async {
        while !started.exists() {
            tokio::task::yield_now().await;
        }
        m.dispose_all().await;
    };
    let (result, _) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        tokio::join!(call, dispose)
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(PluginError::Protocol{message,..}) if message.contains("during")));
}

#[tokio::test]
async fn cancelled_exchange_is_not_reused() {
    let m = manager(&Context::root()).await;
    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("started");
    let script = EXAMPLE.replace(
        "data = request",
        r#"import pathlib, time
        pathlib.Path(request['params']['arguments']['text']).touch()
        time.sleep(30)
        data = request"#,
    );
    activate(&m, "mcp-client", &script).await.unwrap();
    tokio::select! {
        _ = m.call_command(ECHO, json!({"text":marker})) => panic!("unexpected response"),
        _ = async { while !marker.exists() {tokio::task::yield_now().await;} } => {}
    }
    assert!(m.list_commands().await.is_empty());
    m.dispose_all().await;
}

#[tokio::test]
async fn remote_cannot_become_the_mcp_exporter() {
    let manifest = format!("{MANIFEST}\nprovide=['mcp.server']\n[[commands]]\nname='mcp.describe'");
    assert!(bridle_plugin::PluginManifest::parse_str(&manifest).is_err());
}

#[tokio::test]
async fn validates_structured_content() {
    let m = manager(&Context::root()).await;
    activate(
        &m,
        "mcp-client",
        &EXAMPLE.replace("\"structuredContent\": data", "\"structuredContent\": {}"),
    )
    .await
    .unwrap();
    assert!(matches!(
        m.call_command(ECHO, json!({"text":"test"})).await,
        Err(PluginError::Protocol { .. })
    ));
    m.dispose_all().await;
}
