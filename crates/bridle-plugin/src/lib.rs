//! `bridle-plugin`: Manifest parsing, `rpc-stdio` runtime, blue/green hot-reload,
//! rollback, and built-in plugin authoring primitives for Bridle.

pub mod author;
pub mod error;
pub mod manager;
pub mod manifest;
pub mod mcp;
pub mod runtime;
pub mod supervisor;

pub use author::{ValidationReport, plugin_contract, scaffold_python_plugin, validate_plugin_dir};
pub use error::{PluginError, Result};
pub use manager::{
    CompositeRuntime, MutationOutcome, PluginInspection, PluginManager, ReloadOutcome,
};
pub use manifest::{
    CapabilitiesConfig, CommandSpec, IntelligenceConfig, PluginManifest, PluginMeta,
    ProjectManifest, ProjectMeta, ProjectPluginRef, RuntimeConfig, RuntimeKind, ViewSpec,
    bundle_plugin_dir, restore_plugin_files,
};
pub use mcp::{McpStdioInstance, McpStdioRuntime};
pub use runtime::{PluginInstance, PluginRuntime, StdioRpcInstance, StdioRpcRuntime};
pub use supervisor::{ProcessInfo, ProcessSupervisor};

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bridle_core::{Capability, CapabilitySet, Context};
    use bridle_store::ProjectStore;
    use serde_json::json;
    use tempfile::tempdir;

    use super::*;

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

        // 2. Validate it dry-run before mounting.
        let report = validate_plugin_dir(&plugin_dir, &CapabilitySet::new()).await;
        assert!(report.valid, "validation failed: {:?}", report.error);
        assert!(report.ping_ok);
        assert!(report.requires_approval.is_empty());

        // 3. Mount into a live PluginManager backed by libSQL.
        let root = Context::root();
        let store = Arc::new(ProjectStore::open_in_memory().await.unwrap());
        let mgr = PluginManager::new(root.clone(), store.clone());

        let mounted = mgr.mount_or_reload(&plugin_dir).await.unwrap();
        assert!(matches!(
            mounted,
            ReloadOutcome::Active { ref version, .. } if version == "0.1.0"
        ));

        let out_v1 = mgr
            .call_command("song.render", json!({"title": "Wonderwall"}))
            .await
            .unwrap();
        assert_eq!(out_v1["version"], "0.1.0");

        // 4. Mutate plugin (Tier 0 tweak -> v0.2.0) and blue/green hot-reload.
        let toml_v2 = std::fs::read_to_string(plugin_dir.join("plugin.toml"))
            .unwrap()
            .replace("0.1.0", "0.2.0");
        let py_v2 = std::fs::read_to_string(plugin_dir.join("main.py"))
            .unwrap()
            .replace("0.1.0", "0.2.0");
        std::fs::write(plugin_dir.join("plugin.toml"), &toml_v2).unwrap();
        std::fs::write(plugin_dir.join("main.py"), &py_v2).unwrap();

        let reloaded = mgr.reload("song-to-html").await.unwrap();
        assert!(matches!(
            reloaded,
            ReloadOutcome::Active { ref version, .. } if version == "0.2.0"
        ));

        let out_v2 = mgr
            .call_command("song.render", json!({"title": "Wonderwall"}))
            .await
            .unwrap();
        assert_eq!(out_v2["version"], "0.2.0");

        // 5. Introduce a syntax error -> blue/green staging fails, v0.2.0 stays live!
        std::fs::write(plugin_dir.join("main.py"), "this is broken python (((").unwrap();
        assert!(mgr.reload("song-to-html").await.is_err());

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
        assert_eq!(
            gated,
            ReloadOutcome::PendingApproval {
                plugin_id: "song-to-html".into(),
                pending: vec![Capability::FsWrite],
            }
        );

        // 7. Approve Tier 2 capability -> mounts cleanly.
        let approved = mgr
            .approve("song-to-html", &[Capability::FsWrite], "user")
            .await
            .unwrap();
        assert!(matches!(approved, ReloadOutcome::Active { .. }));

        // 8. Rollback restores the previous snapshot cleanly.
        let rolled = mgr.rollback("song-to-html").await.unwrap();
        assert!(matches!(rolled, ReloadOutcome::Active { .. }));

        // 9. Clean teardown.
        mgr.dispose_all().await;
        root.dispose().await;
    }
}
