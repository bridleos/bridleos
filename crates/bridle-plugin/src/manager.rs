use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bridle_core::{Capability, Context, Event, PolicyDecision, PolicyGate};
use bridle_store::ProjectStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::RwLock;
use tracing::{info, warn};

use crate::author::{ValidationReport, validate_plugin_dir};
use crate::error::{PluginError, Result};
use crate::manifest::{PluginManifest, RuntimeKind, bundle_plugin_dir, restore_plugin_files};
use crate::mcp::McpStdioRuntime;
use crate::runtime::{PluginInstance, PluginRuntime, StdioRpcRuntime};

/// Default multi-runtime dispatcher supporting both native `rpc-stdio` and `mcp-stdio` plugins.
#[derive(Default)]
pub struct CompositeRuntime {
    rpc: StdioRpcRuntime,
    mcp: McpStdioRuntime,
}

#[async_trait::async_trait]
impl PluginRuntime for CompositeRuntime {
    async fn spawn(
        &self,
        manifest: &PluginManifest,
        plugin_dir: &Path,
    ) -> Result<Box<dyn PluginInstance>> {
        match manifest.runtime.kind {
            RuntimeKind::RpcStdio => self.rpc.spawn(manifest, plugin_dir).await,
            RuntimeKind::McpStdio => self.mcp.spawn(manifest, plugin_dir).await,
            RuntimeKind::Wasm => Err(PluginError::UnsupportedRuntime("wasm (planned)".into())),
        }
    }
}

/// Full inspection snapshot of a mounted plugin for agent or user authoring.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginInspection {
    pub plugin_id: String,
    pub version: String,
    pub dir: String,
    pub files: BTreeMap<String, String>,
    pub granted_capabilities: Vec<Capability>,
    pub latest_snapshot_id: Option<i64>,
}

/// Outcome of an atomic `PluginManager::mutate` call.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MutationOutcome {
    /// Staging validation failed; live plugin and files on disk were NOT modified.
    ValidationFailed { report: ValidationReport },
    /// Patched, validated, snapshotted, and hot-swapped live.
    Active {
        plugin_id: String,
        version: String,
        snapshot_id: i64,
    },
    /// Validated and written, but held before swap because of new Tier 2 capabilities.
    PendingApproval {
        plugin_id: String,
        pending: Vec<Capability>,
    },
}

/// Outcome of mounting or hot-reloading a plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReloadOutcome {
    /// Plugin mounted or swapped cleanly.
    Active {
        plugin_id: String,
        version: String,
        snapshot_id: i64,
    },
    /// Held before swap because one or more Tier 2 capabilities are unapproved.
    /// If an older version was already running, it remains active untouched.
    PendingApproval {
        plugin_id: String,
        pending: Vec<Capability>,
    },
}

struct ActivePlugin {
    manifest: PluginManifest,
    dir: PathBuf,
    fiber: Context,
    instance: Arc<Box<dyn PluginInstance>>,
}

/// Manages mounted plugins for a project with blue/green hot-reload,
/// consequence-tiered capability gating, snapshotting, and rollback.
pub struct PluginManager {
    project_ctx: Context,
    store: Arc<ProjectStore>,
    runtime: Arc<dyn PluginRuntime>,
    active: RwLock<HashMap<String, ActivePlugin>>,
    /// Tracks directories of plugins held in PendingApproval so `approve()` can mount them.
    pending_dirs: RwLock<HashMap<String, PathBuf>>,
}

impl PluginManager {
    pub fn new(project_ctx: Context, store: Arc<ProjectStore>) -> Self {
        Self::with_runtime(project_ctx, store, Arc::new(CompositeRuntime::default()))
    }

    pub fn with_runtime(
        project_ctx: Context,
        store: Arc<ProjectStore>,
        runtime: Arc<dyn PluginRuntime>,
    ) -> Self {
        Self {
            project_ctx,
            store,
            runtime,
            active: RwLock::new(HashMap::new()),
            pending_dirs: RwLock::new(HashMap::new()),
        }
    }

    /// Mount (or blue/green hot-reload) a plugin from its directory on disk.
    pub async fn mount_or_reload(&self, plugin_dir: impl AsRef<Path>) -> Result<ReloadOutcome> {
        let dir = plugin_dir.as_ref().to_path_buf();
        let (manifest, raw_toml) = PluginManifest::load_from_dir(&dir)?;
        let plugin_id = manifest.plugin.id.clone();

        // 1. Check required `inject` services.
        for dep in &manifest.runtime.inject {
            if !self.project_ctx.has_service(dep) {
                return Err(PluginError::Core(bridle_core::KernelError::MissingService(
                    dep.clone(),
                )));
            }
        }

        // 2. Static consequence-tier check against persisted grants.
        let requested = manifest.capability_set();
        let granted = self.store.list_grants(&plugin_id).await?;
        match PolicyGate::evaluate(&requested, &granted) {
            PolicyDecision::AutoApply => {}
            PolicyDecision::AutoApplySandboxed { audited } => {
                self.store
                    .record_audit(
                        "kernel",
                        "plugin.mount.sandboxed",
                        Some(&plugin_id),
                        &json!({ "audited": audited }),
                    )
                    .await?;
            }
            PolicyDecision::RequiresApproval { pending } => {
                self.pending_dirs
                    .write()
                    .await
                    .insert(plugin_id.clone(), dir);
                self.project_ctx.emit(Event::new(
                    "plugin.approval_required",
                    "bridle-plugin",
                    json!({ "plugin_id": plugin_id, "pending": pending }),
                ));
                return Ok(ReloadOutcome::PendingApproval { plugin_id, pending });
            }
        }

        // 3. Blue/Green Stage: spawn new instance and run init + ping BEFORE touching the old one.
        let staged = self.runtime.spawn(&manifest, &dir).await?;
        if let Err(err) = staged.init().await {
            let _ = staged.shutdown().await;
            return Err(err);
        }
        if let Err(err) = staged.ping().await {
            let _ = staged.shutdown().await;
            return Err(err);
        }

        // 4. Snapshot the validated plugin bundle into libSQL for instant rollback.
        let (files, hash) = bundle_plugin_dir(&dir)?;
        let snapshot_id = self
            .store
            .save_snapshot(
                &plugin_id,
                &manifest.plugin.version,
                &raw_toml,
                &files,
                &hash,
            )
            .await?;

        // 5. Attach the staged instance to a dedicated child fiber with a LIFO disposer.
        let fiber = self.project_ctx.fork(format!("plugin:{plugin_id}"))?;
        let instance = Arc::new(staged);
        let cleanup_instance = instance.clone();
        fiber.on_dispose_async(move || async move {
            let _ = cleanup_instance.shutdown().await;
        })?;

        // 6. Atomic swap + clean teardown of the previous fiber (if any).
        let old = {
            let mut active = self.active.write().await;
            active.insert(
                plugin_id.clone(),
                ActivePlugin {
                    manifest: manifest.clone(),
                    dir,
                    fiber,
                    instance,
                },
            )
        };
        self.pending_dirs.write().await.remove(&plugin_id);

        if let Some(prev) = old {
            info!(plugin = %plugin_id, old_version = %prev.manifest.plugin.version, new_version = %manifest.plugin.version, "hot-swapped plugin");
            prev.fiber.dispose().await;
        } else {
            info!(plugin = %plugin_id, version = %manifest.plugin.version, "mounted plugin");
        }

        self.project_ctx.emit(Event::new(
            "plugin.active",
            "bridle-plugin",
            json!({
                "plugin_id": plugin_id,
                "version": manifest.plugin.version,
                "snapshot_id": snapshot_id,
            }),
        ));

        Ok(ReloadOutcome::Active {
            plugin_id,
            version: manifest.plugin.version,
            snapshot_id,
        })
    }

    /// Reload an already-mounted (or pending) plugin from its directory on disk.
    pub async fn reload(&self, plugin_id: &str) -> Result<ReloadOutcome> {
        let dir = {
            let active = self.active.read().await;
            if let Some(p) = active.get(plugin_id) {
                Some(p.dir.clone())
            } else {
                self.pending_dirs.read().await.get(plugin_id).cloned()
            }
        }
        .ok_or_else(|| PluginError::NotFound(format!("plugin '{plugin_id}'")))?;

        self.mount_or_reload(dir).await
    }

    /// Persist user approval for Tier 2 capabilities and immediately mount/reload the plugin.
    pub async fn approve(
        &self,
        plugin_id: &str,
        caps: &[Capability],
        granted_by: &str,
    ) -> Result<ReloadOutcome> {
        for cap in caps {
            self.store
                .grant_capability(plugin_id, cap, granted_by)
                .await?;
        }
        self.store
            .record_audit(
                granted_by,
                "plugin.approve",
                Some(plugin_id),
                &json!({ "capabilities": caps }),
            )
            .await?;
        self.reload(plugin_id).await
    }

    /// Restore the immediately preceding snapshot from `libSQL` and hot-swap back to it.
    pub async fn rollback(&self, plugin_id: &str) -> Result<ReloadOutcome> {
        let dir = {
            let active = self.active.read().await;
            active
                .get(plugin_id)
                .map(|p| p.dir.clone())
                .ok_or_else(|| PluginError::NotFound(format!("active plugin '{plugin_id}'")))?
        };

        let prev = self
            .store
            .previous_snapshot(plugin_id)
            .await?
            .ok_or_else(|| {
                PluginError::NotFound(format!("previous snapshot for '{plugin_id}'"))
            })?;

        warn!(plugin = %plugin_id, target_version = %prev.version, snapshot_id = prev.id, "rolling back plugin");
        restore_plugin_files(&dir, &prev.files)?;
        self.mount_or_reload(dir).await
    }

    /// Execute a command exposed by any currently active plugin.
    pub async fn call_command(&self, command: &str, args: Value) -> Result<Value> {
        let instance = {
            let active = self.active.read().await;
            active
                .values()
                .find(|p| p.manifest.commands.iter().any(|c| c.name == command))
                .map(|p| p.instance.clone())
        }
        .ok_or_else(|| PluginError::NotFound(format!("command '{command}'")))?;

        instance.call_command(command, args).await
    }

    /// List currently active plugin IDs and versions.
    pub async fn list_active(&self) -> Vec<(String, String)> {
        self.active
            .read()
            .await
            .values()
            .map(|p| (p.manifest.plugin.id.clone(), p.manifest.plugin.version.clone()))
            .collect()
    }

    /// Inspect an active plugin's files, grants, and latest snapshot (used by agents before mutating).
    pub async fn inspect(&self, plugin_id: &str) -> Result<PluginInspection> {
        let (version, dir) = {
            let active = self.active.read().await;
            let p = active
                .get(plugin_id)
                .ok_or_else(|| PluginError::NotFound(format!("active plugin '{plugin_id}'")))?;
            (p.manifest.plugin.version.clone(), p.dir.clone())
        };

        let (files, _) = bundle_plugin_dir(&dir)?;
        let grants = self.store.list_grants(plugin_id).await?;
        let latest_snapshot_id = self
            .store
            .latest_snapshot(plugin_id)
            .await?
            .map(|s| s.id);

        Ok(PluginInspection {
            plugin_id: plugin_id.to_string(),
            version,
            dir: dir.display().to_string(),
            files,
            granted_capabilities: grants.into_iter().collect(),
            latest_snapshot_id,
        })
    }

    /// Atomically stage, validate, and blue/green hot-reload a set of file patches for a plugin.
    ///
    /// If staging validation fails (TOML error, Python syntax error, failed `plugin.ping`),
    /// the live plugin and its files on disk remain completely untouched.
    pub async fn mutate(
        &self,
        plugin_id: &str,
        patches: BTreeMap<String, String>,
    ) -> Result<MutationOutcome> {
        let dir = {
            let active = self.active.read().await;
            active
                .get(plugin_id)
                .map(|p| p.dir.clone())
                .ok_or_else(|| PluginError::NotFound(format!("active plugin '{plugin_id}'")))?
        };

        // 1. Copy current plugin files + apply patches into an isolated temp staging directory.
        let (mut staged_files, _) = bundle_plugin_dir(&dir)?;
        for (rel, content) in patches {
            staged_files.insert(rel, content);
        }

        let staging = tempfile::tempdir()?;
        restore_plugin_files(staging.path(), &staged_files)?;

        // 2. Dry-run validate (manifest parse + PolicyGate + init + ping).
        let granted = self.store.list_grants(plugin_id).await?;
        let report = validate_plugin_dir(staging.path(), &granted).await;
        if !report.valid {
            return Ok(MutationOutcome::ValidationFailed { report });
        }

        // 3. Apply validated files to the real plugin directory and run blue/green reload.
        restore_plugin_files(&dir, &staged_files)?;
        match self.reload(plugin_id).await? {
            ReloadOutcome::Active {
                plugin_id,
                version,
                snapshot_id,
            } => Ok(MutationOutcome::Active {
                plugin_id,
                version,
                snapshot_id,
            }),
            ReloadOutcome::PendingApproval { plugin_id, pending } => {
                Ok(MutationOutcome::PendingApproval { plugin_id, pending })
            }
        }
    }

    /// Cleanly dispose all active plugins.
    pub async fn dispose_all(&self) {
        let plugins: Vec<ActivePlugin> = {
            let mut active = self.active.write().await;
            active.drain().map(|(_, v)| v).collect()
        };
        for p in plugins {
            p.fiber.dispose().await;
        }
    }
}
