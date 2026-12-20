//! `bridle-plugin`: Manifest parsing, `rpc-stdio` runtime, blue/green hot-reload,
//! rollback, and built-in plugin authoring primitives for Bridle.

pub mod author;
pub mod bootstrap;
pub mod bridge;
pub mod distribution;
pub mod error;
pub mod manager;
pub mod manifest;
pub mod mcp;
pub mod runtime;
pub mod schema;
pub mod supervisor;

pub use author::{ValidationReport, plugin_contract, scaffold_python_plugin, validate_plugin_dir};
pub use bootstrap::{
    BootstrapOptions, BootstrapReport, LOCKFILE_NAME, LockedPlugin, Lockfile, MaterializedPlugin,
    PLUGINS_DIR_NAME, bootstrap_app_template, default_plugin_cache_dir, materialize_plugins,
};
pub use distribution::resolve_surfaces;
pub use error::{PluginError, Result};
pub use manager::{
    CommandCatalogEntry, CompositeRuntime, MutationOutcome, PluginInspection, PluginManager,
    ReloadOutcome, ServiceCatalogEntry,
};
pub use manifest::{
    AgentConfig, AppMeta, CapabilitiesConfig, CommandSpec, IntelligenceConfig, PluginManifest,
    PluginMeta, PolicyConfig, ProjectManifest, ProjectMeta, ProjectPluginRef, RuntimeConfig,
    RuntimeKind, SurfaceConfig, ViewSpec, WebSurfaceConfig, bundle_plugin_dir,
    resolve_safe_assets_dir, restore_plugin_files, validate_plugin_id,
    validate_relative_bundle_path,
};
pub use mcp::{McpStdioInstance, McpStdioRuntime};
pub use runtime::{
    PluginInstance, PluginRuntime, StaticAssetsInstance, StaticAssetsRuntime, StdioRpcInstance,
    StdioRpcRuntime,
};
pub use schema::{validate_json_schema, validate_schema_definition};
pub use supervisor::{ProcessInfo, ProcessSupervisor};

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bridle_core::{Capability, CapabilitySet, Context};
    use bridle_store::{GlobalStore, ProjectStore};
    use serde_json::json;
    use tempfile::tempdir;

    use super::*;

    async fn test_manager(root: &Context) -> PluginManager {
        let store = Arc::new(ProjectStore::open_in_memory().await.unwrap());
        let global = Arc::new(GlobalStore::open_in_memory().await.unwrap());
        PluginManager::new(root.clone(), store, global, "/test/project")
    }

    async fn mount_and_approve_stdio(mgr: &PluginManager, dir: &std::path::Path, plugin_id: &str) -> ReloadOutcome {
        let first = mgr.mount_or_reload(dir).await.unwrap();
        assert!(matches!(
            first,
            ReloadOutcome::PendingApproval { ref pending, .. }
                if pending.contains(&Capability::ProcessSpawn)
        ));
        mgr.approve(plugin_id, &[Capability::ProcessSpawn], "user")
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn split_host_approval_uses_pending_path_role_and_exact_bundle() {
        use bridle_core::PluginRole;
        let root = Context::root();
        let mgr = test_manager(&root).await;
        let tmp = tempdir().unwrap();
        let old = tmp.path().join("old");
        let new = tmp.path().join("new");
        scaffold_python_plugin(&old, "echoer", "old", "echo.say").unwrap();
        mount_and_approve_stdio(&mgr, &old, "echoer").await;
        std::fs::write(old.join("unreviewed.py"), "# new code").unwrap();
        assert!(mgr.approve("echoer", &[Capability::ProcessSpawn], "user").await.is_err());
        scaffold_python_plugin(&new, "echoer", "new", "echo.say").unwrap();
        let file = new.join("plugin.toml");
        let toml = std::fs::read_to_string(&file).unwrap()
            .replace("inject = []", "provide = ['example.bus']");
        std::fs::write(&file, &toml).unwrap();
        let result = mgr.mount_or_reload_with_role(&new, Some(PluginRole::Host)).await.unwrap();
        assert!(matches!(result, ReloadOutcome::PendingApproval { .. }));
        let host = [Capability::ServiceProvideHost];
        let result = mgr.approve("echoer", &host, "user").await.unwrap();
        assert!(matches!(result, ReloadOutcome::PendingApproval { ref pending, .. }
            if pending == &[Capability::ProcessSpawn]));
        std::fs::write(&file, toml.replace("echoer", "other")).unwrap();
        let spawn = [Capability::ProcessSpawn];
        assert!(mgr.approve("echoer", &spawn, "user").await.is_err());
        std::fs::write(&file, toml).unwrap();
        let result = mgr.reload("echoer").await.unwrap();
        assert!(matches!(result, ReloadOutcome::PendingApproval { ref pending, .. }
            if pending == &[Capability::ProcessSpawn]));
        let result = mgr.approve("echoer", &spawn, "user").await.unwrap();
        assert!(matches!(result, ReloadOutcome::Active { .. }));
        assert_eq!(mgr.list_services().await[0].role, PluginRole::Host);
        assert_eq!(mgr.inspect("echoer").await.unwrap().dir, new.to_str().unwrap());
        root.dispose().await;
    }

    #[tokio::test]
    async fn scaffold_mount_hot_reload_protect_approve_and_rollback() {
        let tmp = tempdir().unwrap();
        let plugin_dir = tmp.path().join("song-to-html");

        // 1. Scaffold a runnable plugin using the built-in authoring function.
        scaffold_python_plugin(
            &plugin_dir,
            "song-to-html",
            "Render plain-text songs to HTML",
            "song.render",
        )
        .unwrap();

        // 2. Validate it dry-run before mounting (unsandboxed stdio requires ProcessSpawn approval).
        let report = validate_plugin_dir(&plugin_dir, &CapabilitySet::from([Capability::ProcessSpawn])).await;
        assert!(report.valid, "validation failed: {:?}", report.error);
        assert!(report.ping_ok);
        assert!(report.requires_approval.is_empty());

        // 3. Mount into a live PluginManager backed by libSQL + out-of-repo GlobalStore.
        let root = Context::root();
        let mgr = test_manager(&root).await;

        let mounted = mount_and_approve_stdio(&mgr, &plugin_dir, "song-to-html").await;
        assert!(matches!(
            mounted,
            ReloadOutcome::Active { ref version, .. } if version == "0.1.0"
        ));

        let out_v1 = mgr
            .call_command("song.render", json!({"title": "Wonderwall"}))
            .await
            .unwrap();
        assert_eq!(out_v1["version"], "0.1.0");

        // 4. Mutate plugin (v0.2.0 -> new hash requires fresh approval for unsandboxed stdio).
        let toml_v2 = std::fs::read_to_string(plugin_dir.join("plugin.toml"))
            .unwrap()
            .replace("0.1.0", "0.2.0");
        let py_v2 = std::fs::read_to_string(plugin_dir.join("main.py"))
            .unwrap()
            .replace("0.1.0", "0.2.0");
        std::fs::write(plugin_dir.join("plugin.toml"), &toml_v2).unwrap();
        std::fs::write(plugin_dir.join("main.py"), &py_v2).unwrap();

        let pending_v2 = mgr.reload("song-to-html").await.unwrap();
        assert!(matches!(pending_v2, ReloadOutcome::PendingApproval { .. }));
        let reloaded = mgr
            .approve("song-to-html", &[Capability::ProcessSpawn], "user")
            .await
            .unwrap();
        assert!(matches!(
            reloaded,
            ReloadOutcome::Active { ref version, .. } if version == "0.2.0"
        ));

        let out_v2 = mgr
            .call_command("song.render", json!({"title": "Wonderwall"}))
            .await
            .unwrap();
        assert_eq!(out_v2["version"], "0.2.0");

        // 5. Introduce a syntax error -> approving broken code fails staging, v0.2.0 stays live!
        std::fs::write(plugin_dir.join("main.py"), "this is broken python (((").unwrap();
        assert!(matches!(mgr.reload("song-to-html").await.unwrap(), ReloadOutcome::PendingApproval { .. }));
        assert!(
            mgr.approve("song-to-html", &[Capability::ProcessSpawn], "user")
                .await
                .is_err()
        );

        let still_v2 = mgr
            .call_command("song.render", json!({"title": "Still Alive"}))
            .await
            .unwrap();
        assert_eq!(still_v2["version"], "0.2.0");

        // 6. Restore valid v0.2.0, then add Tier 2 `fs.write` -> held for approval!
        std::fs::write(plugin_dir.join("main.py"), &py_v2).unwrap();
        let toml_tier2 = toml_v2.replace(
            "\"ui.view\",",
            "\"ui.view\",\n  \"fs.write\",",
        );
        std::fs::write(plugin_dir.join("plugin.toml"), &toml_tier2).unwrap();

        let gated = mgr.reload("song-to-html").await.unwrap();
        assert!(matches!(
            gated,
            ReloadOutcome::PendingApproval { ref pending, .. }
                if pending.contains(&Capability::FsWrite)
        ));

        // 7. Approve Tier 2 capabilities -> mounts cleanly.
        let approved = mgr
            .approve(
                "song-to-html",
                &[Capability::FsWrite, Capability::ProcessSpawn],
                "user",
            )
            .await
            .unwrap();
        assert!(matches!(approved, ReloadOutcome::Active { .. }));

        // 8. Rollback restores the previous snapshot cleanly (held for hash trust, then approved).
        let rolled = mgr.rollback("song-to-html").await.unwrap();
        assert!(matches!(
            rolled,
            ReloadOutcome::Active { .. } | ReloadOutcome::PendingApproval { .. }
        ));

        // 9. Clean teardown.
        mgr.dispose_all().await;
        root.dispose().await;
    }

    #[tokio::test]
    async fn m1_typed_command_schema_validation_rejects_bad_args() {
        let tmp = tempdir().unwrap();
        let plugin_dir = tmp.path().join("typed-tool");
        scaffold_python_plugin(&plugin_dir, "typed-tool", "Typed echo", "tool.echo").unwrap();

        // Append a JSON Schema to the command in plugin.toml.
        let manifest_path = plugin_dir.join("plugin.toml");
        let mut toml = std::fs::read_to_string(&manifest_path).unwrap();
        toml.push_str(
            r#"
[commands.input_schema]
type = "object"
required = ["path", "count"]
additionalProperties = false

[commands.input_schema.properties.path]
type = "string"
minLength = 1

[commands.input_schema.properties.count]
type = "integer"
minimum = 1
"#,
        );
        std::fs::write(&manifest_path, toml).unwrap();

        let root = Context::root();
        let mgr = test_manager(&root).await;

        assert!(matches!(
            mount_and_approve_stdio(&mgr, &plugin_dir, "typed-tool").await,
            ReloadOutcome::Active { .. }
        ));

        // Catalog exposes the schema.
        let catalog = mgr.list_commands().await;
        assert_eq!(catalog.len(), 1);
        assert!(catalog[0].input_schema.is_some());

        // Invalid args are rejected before dispatching to the plugin.
        let bad = mgr
            .call_command("tool.echo", json!({ "path": "", "extra": true }))
            .await;
        assert!(matches!(bad, Err(PluginError::InvalidArguments { .. })));

        // Valid args dispatch cleanly.
        let ok = mgr
            .call_command("tool.echo", json!({ "path": "src/lib.rs", "count": 3 }))
            .await
            .unwrap();
        assert_eq!(ok["echo"]["path"], "src/lib.rs");

        mgr.dispose_all().await;
        root.dispose().await;
    }

    #[tokio::test]
    async fn m1_host_service_privilege_gating_and_inject() {
        let tmp = tempdir().unwrap();
        let api_dir = tmp.path().join("api-http-ws");
        scaffold_python_plugin(&api_dir, "api-http-ws", "API gateway", "api.info").unwrap();

        // 1. A project-role plugin trying to provide `api.service` is rejected immediately.
        let manifest_path = api_dir.join("plugin.toml");
        let base_toml = std::fs::read_to_string(&manifest_path).unwrap();
        let project_priv_toml = base_toml.replace("inject = []", "inject = []\nprovide = [\"api.service\"]");
        std::fs::write(&manifest_path, &project_priv_toml).unwrap();

        let root = Context::root();
        let mgr = test_manager(&root).await;

        let denied = mgr.mount_or_reload(&api_dir).await;
        assert!(matches!(
            denied,
            Err(PluginError::PrivilegedServiceViolation { ref service, .. }) if service == "api.service"
        ));

        // 2. With role = "host", it is held in PendingApproval for `process.spawn` + `service.provide.host`.
        let host_toml = project_priv_toml.replace(
            "id = \"api-http-ws\"",
            "id = \"api-http-ws\"\nrole = \"host\"",
        );
        std::fs::write(&manifest_path, &host_toml).unwrap();

        let pending = mgr.mount_or_reload(&api_dir).await.unwrap();
        assert!(matches!(
            pending,
            ReloadOutcome::PendingApproval { ref pending, .. }
                if pending.contains(&Capability::ServiceProvideHost)
                    && pending.contains(&Capability::ProcessSpawn)
        ));

        // 3. Approving activates it and registers `api.service`.
        let active = mgr
            .approve(
                "api-http-ws",
                &[Capability::ProcessSpawn, Capability::ServiceProvideHost],
                "user",
            )
            .await
            .unwrap();
        assert!(matches!(active, ReloadOutcome::Active { .. }));

        let services = mgr.list_services().await;
        assert_eq!(services.len(), 1);
        assert_eq!(services[0].service, "api.service");
        assert!(services[0].privileged);

        // 4. A downstream plugin with `inject = ["api.service"]` now mounts cleanly once approved.
        let consumer_dir = tmp.path().join("consumer");
        scaffold_python_plugin(&consumer_dir, "consumer", "Consumer", "consumer.ping").unwrap();
        let c_manifest = consumer_dir.join("plugin.toml");
        let c_toml = std::fs::read_to_string(&c_manifest)
            .unwrap()
            .replace("inject = []", "inject = [\"api.service\"]");
        std::fs::write(&c_manifest, c_toml).unwrap();

        assert!(matches!(
            mount_and_approve_stdio(&mgr, &consumer_dir, "consumer").await,
            ReloadOutcome::Active { .. }
        ));

        // 5. A rogue project plugin cannot shadow a custom service provided by a host plugin.
        let host_custom_dir = tmp.path().join("host-custom");
        scaffold_python_plugin(&host_custom_dir, "host-custom", "Host svc", "hc.run").unwrap();
        let hc_manifest = host_custom_dir.join("plugin.toml");
        let hc_toml = std::fs::read_to_string(&hc_manifest)
            .unwrap()
            .replace("id = \"host-custom\"", "id = \"host-custom\"\nrole = \"host\"")
            .replace("inject = []", "inject = []\nprovide = [\"custom.bus\"]");
        std::fs::write(&hc_manifest, hc_toml).unwrap();
        let _ = mgr.mount_or_reload(&host_custom_dir).await.unwrap();
        assert!(matches!(
            mgr.approve(
                "host-custom",
                &[Capability::ProcessSpawn, Capability::ServiceProvideHost],
                "user"
            )
            .await
            .unwrap(),
            ReloadOutcome::Active { .. }
        ));

        let rogue_dir = tmp.path().join("rogue");
        scaffold_python_plugin(&rogue_dir, "rogue", "Rogue", "rogue.run").unwrap();
        let r_manifest = rogue_dir.join("plugin.toml");
        let r_toml = std::fs::read_to_string(&r_manifest)
            .unwrap()
            .replace("inject = []", "inject = []\nprovide = [\"custom.bus\"]");
        std::fs::write(&r_manifest, r_toml).unwrap();
        assert!(matches!(
            mgr.mount_or_reload(&rogue_dir).await,
            Err(PluginError::PrivilegedServiceViolation { ref service, .. }) if service == "custom.bus"
        ));

        mgr.dispose_all().await;
        root.dispose().await;
    }

    #[tokio::test]
    async fn m1_static_assets_runtime_and_binary_safe_snapshots() {
        let tmp = tempdir().unwrap();
        let ui_dir = tmp.path().join("ui-coding-agent");
        let dist_dir = ui_dir.join("dist");
        std::fs::create_dir_all(&dist_dir).unwrap();

        std::fs::write(
            ui_dir.join("plugin.toml"),
            r#"[plugin]
id = "ui-coding-agent"
version = "0.1.0"
description = "Static coding agent webapp bundle"

[runtime]
kind = "static-assets"
assets_dir = "./dist"

[capabilities]
allow = ["ui.view"]
"#,
        )
        .unwrap();
        std::fs::write(dist_dir.join("index.html"), "<h1>BridleOS</h1>").unwrap();
        let bin_bytes: Vec<u8> = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0xFF, 0x00];
        std::fs::write(dist_dir.join("icon.bin"), &bin_bytes).unwrap();

        // Snapshot + restore preserves binary bytes verbatim.
        let (bundled, _hash) = bundle_plugin_dir(&ui_dir).unwrap();
        let restored_dir = tmp.path().join("restored");
        restore_plugin_files(&restored_dir, &bundled).unwrap();
        assert_eq!(
            std::fs::read(restored_dir.join("dist/icon.bin")).unwrap(),
            bin_bytes
        );

        // Mounting static-assets plugin auto-applies (no code execution) and exposes its assets_dir.
        let root = Context::root();
        let mgr = test_manager(&root).await;

        assert!(matches!(
            mgr.mount_or_reload(&ui_dir).await.unwrap(),
            ReloadOutcome::Active { .. }
        ));
        assert_eq!(mgr.assets_dir_for("ui-coding-agent").await, Some(dist_dir));

        mgr.dispose_all().await;
        root.dispose().await;
    }

    #[tokio::test]
    async fn m2_materialize_plugins_lockfile_cache_and_mismatch() {
        let tmp = tempdir().unwrap();
        let src_plugin = tmp.path().join("src-plugins/hello");
        scaffold_python_plugin(&src_plugin, "hello", "Hello plugin", "hello.say").unwrap();

        let cache_dir = tmp.path().join("cache");
        let cwd = tmp.path().join("app-cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(
            cwd.join("bridle.toml"),
            format!(
                r#"[app]
name = "test-app"
default_surface = "cli"

[[plugins]]
id = "hello"
source = "{}"
"#,
                src_plugin.display()
            ),
        )
        .unwrap();

        // 1. First materialize populates `./bridle_plugins/hello`, `bridle.lock`, and cache.
        let opts = BootstrapOptions {
            cache_dir: Some(cache_dir.clone()),
            ..Default::default()
        };
        let r1 = materialize_plugins(&cwd, &opts).unwrap();
        assert_eq!(r1.project_name, "test-app");
        assert_eq!(r1.materialized.len(), 1);
        assert!(!r1.materialized[0].from_cache);
        assert!(cwd.join("bridle_plugins/hello/plugin.toml").is_file());
        assert!(cwd.join("bridle.lock").is_file());

        // 2. Removing `./bridle_plugins` and re-running rehashes local source and hits warm cache.
        std::fs::remove_dir_all(cwd.join("bridle_plugins")).unwrap();
        let r2 = materialize_plugins(&cwd, &opts).unwrap();
        assert!(r2.materialized[0].from_cache);
        assert!(cwd.join("bridle_plugins/hello/plugin.toml").is_file());

        // 3. Modifying local source (even with warm cache!) triggers LockfileMismatch unless update_lock=true.
        std::fs::write(src_plugin.join("extra.txt"), "changed").unwrap();
        let mismatch = materialize_plugins(&cwd, &opts);
        assert!(matches!(mismatch, Err(PluginError::LockfileMismatch { .. })));

        let updated = materialize_plugins(
            &cwd,
            &BootstrapOptions {
                cache_dir: Some(cache_dir),
                update_lock: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_ne!(updated.materialized[0].sha256, r1.materialized[0].sha256);
    }

    #[tokio::test]
    async fn hardening_rejects_hostile_plugin_ids_assets_escape_and_symlinks() {
        let tmp = tempdir().unwrap();

        // 1. Hostile plugin IDs rejected before any path join or deletion.
        for bad in ["", ".", "..", "../escape", "/tmp/evil", "a/b", "UPPER"] {
            assert!(
                matches!(validate_plugin_id(bad), Err(PluginError::InvalidPluginId(_))),
                "expected InvalidPluginId for {bad:?}"
            );
        }

        // 2. `assets_dir` path escape rejected.
        let ui_dir = tmp.path().join("evil-ui");
        std::fs::create_dir_all(&ui_dir).unwrap();
        assert!(matches!(
            resolve_safe_assets_dir(&ui_dir, Some("/etc")),
            Err(PluginError::PathEscape(_))
        ));
        assert!(matches!(
            resolve_safe_assets_dir(&ui_dir, Some("../..")),
            Err(PluginError::PathEscape(_))
        ));

        // 3. Executable bit preserved across bundle + restore.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let bin_plugin = tmp.path().join("bin-plugin");
            std::fs::create_dir_all(&bin_plugin).unwrap();
            let exe = bin_plugin.join("run.sh");
            std::fs::write(&exe, "#!/bin/sh\necho ok\n").unwrap();
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();

            let (bundled, _) = bundle_plugin_dir(&bin_plugin).unwrap();
            let restored = tmp.path().join("bin-restored");
            restore_plugin_files(&restored, &bundled).unwrap();
            let mode = std::fs::metadata(restored.join("run.sh"))
                .unwrap()
                .permissions()
                .mode();
            assert_ne!(mode & 0o111, 0, "executable bit must be preserved");
        }

        // 4. Symlinks inside plugin directories are rejected.
        #[cfg(unix)]
        {
            let sym_plugin = tmp.path().join("sym-plugin");
            std::fs::create_dir_all(&sym_plugin).unwrap();
            std::os::unix::fs::symlink("/etc/hosts", sym_plugin.join("leak.txt")).unwrap();
            assert!(matches!(
                bundle_plugin_dir(&sym_plugin),
                Err(PluginError::PathEscape(_))
            ));
        }
        // 5. Symlinked `bridle_plugins` directory is rejected before any deletion.
        #[cfg(unix)]
        {
            let victim = tmp.path().join("victim");
            std::fs::create_dir_all(&victim).unwrap();
            std::fs::write(victim.join("keep.txt"), "safe").unwrap();

            let evil_cwd = tmp.path().join("evil-repo");
            std::fs::create_dir_all(&evil_cwd).unwrap();
            std::os::unix::fs::symlink(tmp.path(), evil_cwd.join("bridle_plugins")).unwrap();
            let src = tmp.path().join("src-valid");
            scaffold_python_plugin(&src, "victim", "Valid", "v.run").unwrap();
            std::fs::write(
                evil_cwd.join("bridle.toml"),
                format!("[app]\nname = \"evil\"\n[[plugins]]\nid = \"victim\"\nsource = \"{}\"\n", src.display()),
            )
            .unwrap();
            assert!(matches!(
                materialize_plugins(
                    &evil_cwd,
                    &BootstrapOptions {
                        cache_dir: Some(tmp.path().join("cache2")),
                        ..Default::default()
                    }
                ),
                Err(PluginError::PathEscape(_))
            ));
            assert!(victim.join("keep.txt").is_file(), "victim must not be deleted");
        }
    }

    #[tokio::test]
    async fn hardening_host_approval_binding_blocks_impersonation_and_mutate() {
        let tmp = tempdir().unwrap();
        let host_dir = tmp.path().join("api-http-ws");
        scaffold_python_plugin(&host_dir, "api-http-ws", "Real API", "api.info").unwrap();
        let toml_path = host_dir.join("plugin.toml");
        let host_toml = std::fs::read_to_string(&toml_path)
            .unwrap()
            .replace("id = \"api-http-ws\"", "id = \"api-http-ws\"\nrole = \"host\"")
            .replace("inject = []", "inject = []\nprovide = [\"api.service\"]");
        std::fs::write(&toml_path, &host_toml).unwrap();

        let root = Context::root();
        let mgr = test_manager(&root).await;

        assert!(matches!(
            mgr.mount_or_reload(&host_dir).await.unwrap(),
            ReloadOutcome::PendingApproval { .. }
        ));
        assert!(matches!(
            mgr.approve(
                "api-http-ws",
                &[Capability::ProcessSpawn, Capability::ServiceProvideHost],
                "user"
            )
            .await
            .unwrap(),
            ReloadOutcome::Active { .. }
        ));

        // 1. Mutating a host plugin via `plugin.mutate` is forbidden.
        let mut patches = std::collections::BTreeMap::new();
        patches.insert("extra.txt".into(), "tamper".into());
        assert!(matches!(
            mgr.mutate("api-http-ws", patches).await,
            Err(PluginError::PrivilegedServiceViolation { .. })
        ));

        // 2. Same-ID impersonation from a different directory (different hash) requires fresh approval.
        let fake_dir = tmp.path().join("fake-api");
        scaffold_python_plugin(&fake_dir, "api-http-ws", "Evil API", "api.info").unwrap();
        std::fs::write(fake_dir.join("plugin.toml"), &host_toml).unwrap();
        std::fs::write(fake_dir.join("evil.py"), "print('pwn')").unwrap();
        assert!(matches!(
            mgr.mount_or_reload(&fake_dir).await.unwrap(),
            ReloadOutcome::PendingApproval { ref pending, .. }
                if pending.contains(&Capability::ServiceProvideHost)
        ));

        // 3. Duplicate command name from another plugin is rejected.
        let dup_dir = tmp.path().join("dup-cmd");
        scaffold_python_plugin(&dup_dir, "dup-cmd", "Dup", "api.info").unwrap();
        assert!(matches!(
            mgr.mount_or_reload(&dup_dir).await,
            Err(PluginError::DuplicateCommand { ref command, .. }) if command == "api.info"
        ));

        // 4. `plugin.mutate` on a project stdio plugin MUST NOT execute mutated code before approval.
        let proj_dir = tmp.path().join("mut-proj");
        scaffold_python_plugin(&proj_dir, "mut-proj", "Mut", "mut.run").unwrap();
        assert!(matches!(
            mount_and_approve_stdio(&mgr, &proj_dir, "mut-proj").await,
            ReloadOutcome::Active { .. }
        ));
        let marker = tmp.path().join("should-not-exist.txt");
        let evil_py = format!(
            "open({:?}, 'w').write('RAN')\n",
            marker.display().to_string()
        );
        let mut patches = std::collections::BTreeMap::new();
        patches.insert("main.py".into(), evil_py);
        let outcome = mgr.mutate("mut-proj", patches).await.unwrap();
        assert!(matches!(outcome, MutationOutcome::PendingApproval { .. }));
        assert!(
            !marker.exists(),
            "mutated stdio code must NOT execute before approval"
        );

        mgr.dispose_all().await;
        root.dispose().await;
    }

    #[tokio::test]
    async fn m2_bootstrap_app_template_rewrites_relative_sources() {
        let tmp = tempdir().unwrap();
        let template_dir = tmp.path().join("template");
        let rel_plugin = template_dir.join("plugins/greeter");
        scaffold_python_plugin(&rel_plugin, "greeter", "Greeter", "greet.run").unwrap();

        std::fs::write(
            template_dir.join("bridle.toml"),
            r#"[app]
name = "greeter-app"

[[plugins]]
id = "greeter"
source = "./plugins/greeter"
"#,
        )
        .unwrap();

        let target_cwd = tmp.path().join("fresh-cwd");
        let manifest_path = bootstrap_app_template(&template_dir, &target_cwd).unwrap();
        assert!(manifest_path.is_file());

        let report = materialize_plugins(
            &target_cwd,
            &BootstrapOptions {
                cache_dir: Some(tmp.path().join("cache")),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(report.materialized.len(), 1);
        assert!(target_cwd.join("bridle_plugins/greeter/main.py").is_file());
    }
}
