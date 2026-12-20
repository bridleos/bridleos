use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bridle_core::{
    Capability, CapabilitySet, ConsequenceTier, Context, Event, FiberId, PluginRole, PolicyDecision, PolicyGate,
    is_privileged_host_service,
};
use bridle_store::{GlobalStore, ProjectStore};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::RwLock;
use tracing::{info, warn};

use crate::author::{ValidationReport, validate_plugin_dir};
use crate::error::{PluginError, Result};
use crate::manifest::{
    PluginManifest, RuntimeKind, bundle_plugin_dir, resolve_safe_assets_dir,
    restore_plugin_files, validate_relative_bundle_path,
};
use crate::mcp::McpStdioRuntime;
use crate::runtime::{PluginInstance, PluginRuntime, StaticAssetsRuntime, StdioRpcRuntime};
use crate::schema::validate_json_schema;

/// Default multi-runtime dispatcher supporting `rpc-stdio`, `mcp-stdio`, and `static-assets` plugins.
#[derive(Default)]
pub struct CompositeRuntime {
    rpc: StdioRpcRuntime,
    mcp: McpStdioRuntime,
    static_assets: StaticAssetsRuntime,
}

impl CompositeRuntime {
    pub fn with_project_root(project_root: PathBuf) -> Self {
        Self {
            rpc: StdioRpcRuntime {
                project_root: Some(project_root),
                ..StdioRpcRuntime::default()
            },
            mcp: McpStdioRuntime::default(),
            static_assets: StaticAssetsRuntime,
        }
    }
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
            RuntimeKind::StaticAssets => self.static_assets.spawn(manifest, plugin_dir).await,
            RuntimeKind::Wasm => Err(PluginError::UnsupportedRuntime("wasm (planned)".into())),
        }
    }
}

/// Entry in the typed command/tool catalog exposed by active plugins.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandCatalogEntry {
    pub plugin_id: String,
    pub name: String,
    pub description: String,
    pub input_schema: Option<Value>,
    pub output_schema: Option<Value>,
    pub required_capabilities: Vec<Capability>,
}

/// Entry in the active service provider registry for a project.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceCatalogEntry {
    pub service: String,
    pub plugin_id: String,
    pub role: PluginRole,
    pub privileged: bool,
}

/// Full inspection snapshot of a mounted plugin for agent or user authoring.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginInspection {
    pub plugin_id: String,
    /// Identity of the running snapshot, not of potentially edited source files.
    #[serde(default)]
    pub active_sha256: String,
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
    // Serialize MCP authorization with dispatch, not with unrelated plugins.
    mcp_queue: Option<Arc<tokio::sync::Mutex<()>>>,
    manifest: PluginManifest,
    hash: String,
    role: PluginRole,
    role_override: Option<PluginRole>,
    runtime_dir: PathBuf,
    dir: PathBuf,
    fiber: Context,
    instance: Arc<Box<dyn PluginInstance>>,
}

impl ActivePlugin {
    fn available(&self) -> bool {
        self.fiber.state() == bridle_core::FiberState::Active && !self.instance.retired()
    }
}

#[derive(Debug, Clone)]
struct ProvidedServiceRecord {
    plugin_id: String,
    role: PluginRole,
    fiber_id: FiberId,
}

#[derive(Debug, Clone)]
struct PendingEntry {
    dir: PathBuf,
    role_override: Option<PluginRole>,
    hash: String,
    reviewed: CapabilitySet,
}

struct Approval<'a> {
    caps: &'a [Capability],
    granted_by: &'a str,
    pinned: bool,
}

/// Manages mounted plugins for a project with blue/green hot-reload,
/// out-of-repo consequence-tiered capability gating (stored in `GlobalStore`),
/// hash-bound stdio/host trust, snapshotting, and rollback.
pub struct PluginManager {
    project_ctx: Context,
    project_key: String,
    store: Arc<ProjectStore>,
    global_store: Arc<GlobalStore>,
    runtime: Arc<dyn PluginRuntime>,
    active: RwLock<HashMap<String, ActivePlugin>>,
    /// Services provided by active plugins in this project context.
    provided_services: Arc<RwLock<HashMap<String, ProvidedServiceRecord>>>,
    /// Tracks directories of plugins held in PendingApproval so `approve()` can mount them.
    pending_dirs: RwLock<HashMap<String, PendingEntry>>,
}

impl PluginManager {
    pub fn new(
        project_ctx: Context,
        store: Arc<ProjectStore>,
        global_store: Arc<GlobalStore>,
        project_key: impl Into<String>,
    ) -> Self {
        let key = project_key.into();
        let runtime = Arc::new(CompositeRuntime::with_project_root(PathBuf::from(&key)));
        Self::with_runtime(project_ctx, store, global_store, key, runtime)
    }

    pub fn with_runtime(
        project_ctx: Context,
        store: Arc<ProjectStore>,
        global_store: Arc<GlobalStore>,
        project_key: impl Into<String>,
        runtime: Arc<dyn PluginRuntime>,
    ) -> Self {
        Self {
            project_ctx,
            project_key: project_key.into(),
            store,
            global_store,
            runtime,
            active: RwLock::new(HashMap::new()),
            provided_services: Arc::new(RwLock::new(HashMap::new())),
            pending_dirs: RwLock::new(HashMap::new()),
        }
    }

    /// Mount (or blue/green hot-reload) a plugin from its directory on disk.
    pub async fn mount_or_reload(&self, plugin_dir: impl AsRef<Path>) -> Result<ReloadOutcome> {
        self.mount_or_reload_with_role(plugin_dir, None).await
    }

    /// Mount (or blue/green hot-reload) a plugin with an optional `PluginRole` override
    /// (typically supplied by `bridle.toml` `role = "host"`).
    pub async fn mount_or_reload_with_role(
        &self,
        plugin_dir: impl AsRef<Path>,
        role_override: Option<PluginRole>,
    ) -> Result<ReloadOutcome> {
        self.mount(
            plugin_dir.as_ref().to_owned(),
            role_override,
            None,
            None,
            None,
        )
        .await
    }

    /// Check project identity and lock against the actual bundle used for activation.
    pub async fn mount_project_plugin(
        &self,
        dir: &Path,
        role_override: Option<PluginRole>,
        id: &str,
        lock: Option<&str>,
    ) -> Result<ReloadOutcome> {
        self.mount(dir.to_owned(), role_override, Some(id), lock, None)
            .await
    }

    async fn mount(
        &self,
        dir: PathBuf,
        role_override: Option<PluginRole>,
        expected_id: Option<&str>,
        expected_hash: Option<&str>,
        approval: Option<Approval<'_>>,
    ) -> Result<ReloadOutcome> {
        let (files, hash) = bundle_plugin_dir(&dir)?;
        if let Some(pin) = expected_hash && pin != hash {
            if approval.is_some() {
                return Err(PluginError::InvalidArguments {
                    command: "plugin.approve".into(),
                    errors: vec!["bundle changed; reload and review the plugin again".into()],
                });
            }
            return Err(PluginError::LockfileMismatch {
                plugin_id: expected_id.unwrap_or_default().into(),
                expected: pin.into(),
                actual: hash,
            });
        }
        // Never reopen a project manifest after hashing the bundle.
        let encoded = files.get("plugin.toml")
            .ok_or_else(|| PluginError::NotFound("plugin.toml".into()))?;
        let raw_toml = String::from_utf8(crate::manifest::snapshot_bytes(encoded)?.1)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let mut manifest = PluginManifest::parse_str(&raw_toml)?;
        let plugin_id = manifest.plugin.id.clone();
        if let Some(id) = expected_id
            && id != plugin_id
        {
            return Err(PluginError::InvalidManifest {
                plugin_id: id.into(),
                reason: format!("unexpected plugin.id '{plugin_id}'"),
            });
        }
        let effective_role = manifest.effective_role(role_override);

        // 0. Host-service privilege & duplicate command enforcement.
        self.check_service_and_command_collisions(&plugin_id, effective_role, &manifest)
            .await?;

        // 1. Check required `inject` services (kernel context OR active plugin providers).
        {
            let services = self.live_services().await;
            for dep in &manifest.runtime.inject {
                if !self.project_ctx.has_service(dep) && !services.contains_key(dep) {
                    return Err(PluginError::Core(bridle_core::KernelError::MissingService(
                        dep.clone(),
                    )));
                }
            }
        }

        // 2. Static consequence-tier check against out-of-repo grants in `GlobalStore`.
        // All unsandboxed stdio plugins and all host/privileged providers require hash-bound
        // trust for `(bundle_hash, provided_services)` stored in `GlobalStore`.
        let requested = manifest.effective_capabilities(role_override);
        let is_stdio = matches!(
            manifest.runtime.kind,
            RuntimeKind::RpcStdio | RuntimeKind::McpStdio
        );
        let is_host_gated =
            effective_role == PluginRole::Host || manifest.provides_privileged_service();
        let mut trust_caps = CapabilitySet::new();
        if is_stdio {
            trust_caps.insert(Capability::ProcessSpawn);
        }
        if is_host_gated {
            trust_caps.insert(Capability::ServiceProvideHost);
        }
        let needs_hash_trust = !trust_caps.is_empty();
        // Legacy callers can approve in parts. Never carry consent across a
        // change in bundle, directory or project-supplied authority.
        let mut reviewed = self.pending_dirs.read().await.get(&plugin_id)
            .filter(|p| p.hash == hash && p.dir == dir && p.role_override == role_override)
            .map(|p| p.reviewed.clone()).unwrap_or_default();
        let evaluate = || async {
            let granted = self
                .global_store
                .list_grants(&self.project_key, &plugin_id)
                .await?;
            let bundle_trusted = if needs_hash_trust {
                self.global_store
                    .is_plugin_bundle_trusted(
                        &self.project_key,
                        &plugin_id,
                        &hash,
                        &manifest.runtime.provide,
                    )
                    .await?
            } else {
                true
            };

            Ok::<_, PluginError>((PolicyGate::evaluate(&requested, &granted), bundle_trusted))
        };
        let enforce_trust = |(decision, trusted): (PolicyDecision, bool), reviewed: &CapabilitySet| {
            if trusted {
                return decision;
            }
            let mut pending = match decision {
                PolicyDecision::RequiresApproval { pending } => pending,
                _ => Vec::new(),
            };
            for cap in trust_caps.difference(reviewed) {
                if !pending.contains(cap) {
                    pending.push(cap.clone());
                }
            }
            // Only persisted trust can authorize execution, not in-memory partial consent.
            if pending.is_empty() {
                pending.extend(trust_caps.iter().cloned());
            }
            PolicyDecision::RequiresApproval { pending }
        };
        let mut decision = enforce_trust(evaluate().await?, &reviewed);
        // Materialize only candidates that may execute. Check the restoration before
        // writing grants; retain it until the plugin shuts down (including late imports).
        let snapshot = if needs_hash_trust && (approval.is_some()
            || !matches!(decision, PolicyDecision::RequiresApproval { .. })) {
            let builder = &mut tempfile::Builder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                builder.permissions(std::fs::Permissions::from_mode(0o700));
            }
            let snapshot = builder.tempdir()?;
            restore_plugin_files(snapshot.path(), &files)?;
            if bundle_plugin_dir(snapshot.path())?.1 != hash {
                return Err(PluginError::PathEscape("inexact plugin snapshot".into()));
            }
            Some(snapshot)
        } else {
            None
        };
        if let Some(Approval {
            caps,
            granted_by,
            pinned,
        }) = approval
        {
            let pending = match &decision {
                PolicyDecision::RequiresApproval { pending } => pending.as_slice(),
                _ => &[],
            };
            if caps.iter().any(|cap| !requested.contains(cap))
                || (pinned
                    && (pending.iter().any(|c| !caps.contains(c))
                        || caps.iter().any(|c| !pending.contains(c))))
            {
                return Err(PluginError::InvalidArguments {
                    command: "plugin.approve".into(),
                    errors: vec!["capabilities do not match the reviewed plugin".into()],
                });
            }
            for cap in caps {
                self.global_store
                    .grant_capability(&self.project_key, &plugin_id, cap, granted_by)
                    .await?;
            }
            reviewed.extend(caps.iter().filter(|c| trust_caps.contains(c)).cloned());
            if needs_hash_trust && trust_caps.is_subset(&reviewed) {
                self.global_store
                    .trust_plugin_bundle(
                        &self.project_key,
                        &plugin_id,
                        &hash,
                        &manifest.runtime.provide,
                        granted_by,
                    )
                    .await?;
            }
            self.store
                .record_audit(
                    granted_by,
                    "plugin.approve",
                    Some(&plugin_id),
                    &json!({
                        "capabilities": caps, "sha256": hash,
                        "provide": manifest.runtime.provide, "role": effective_role,
                    }),
                )
                .await?;
            // Recheck persisted policy even for partial, unpinned legacy approvals.
            decision = enforce_trust(evaluate().await?, &reviewed);
        }

        match decision {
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
                self.pending_dirs.write().await.insert(
                    plugin_id.clone(),
                    PendingEntry {
                        dir,
                        role_override,
                        hash,
                        reviewed,
                    },
                );
                self.project_ctx.emit(Event::new(
                    "plugin.approval_required",
                    "bridle-plugin",
                    json!({
                        "project_path": self.project_key,
                        "plugin_id": plugin_id,
                        "pending": pending,
                    }),
                ));
                return Ok(ReloadOutcome::PendingApproval { plugin_id, pending });
            }
        }

        // 3. Blue/Green Stage: spawn new instance and run init + ping BEFORE touching the old one.
        // Plain static assets expose their original, editable path. Host providers
        // and executable plugins must use the exact approved snapshot instead.
        let runtime_dir = snapshot.as_ref().map_or(dir.as_path(), |s| s.path()).to_owned();
        let staged = self.runtime.spawn(&manifest, &runtime_dir).await?;
        if let Err(err) = staged.init().await {
            let _ = staged.shutdown().await;
            return Err(err);
        }
        if let Err(err) = staged.ping().await {
            let _ = staged.shutdown().await;
            return Err(err);
        }

        // Explicit commands are a legacy allowlist, never expand it via discovery.
        let mcp_queue = (manifest.runtime.kind == RuntimeKind::McpStdio)
            .then(|| Arc::new(tokio::sync::Mutex::new(())));
        if mcp_queue.is_some() && manifest.commands.is_empty() {
            manifest.commands = match crate::mcp::import_tools(&*staged, &plugin_id, &requested).await {
                Ok(tools) => tools,
                Err(err) => {
                    let _ = staged.shutdown().await;
                    return Err(err);
                }
            };
        } else if mcp_queue.is_some() {
            for spec in &mut manifest.commands {
                spec.required_capabilities = requested.iter().cloned().collect();
            }
        }

        // 4. Snapshot the validated plugin bundle into libSQL for instant rollback.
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
        let fiber_id = fiber.id();
        let instance = Arc::new(staged);
        let cleanup_instance = instance.clone();
        fiber.on_dispose_async(move || async move {
            let _ = cleanup_instance.shutdown().await;
            drop(snapshot);
        })?;

        // Register provided services under write lock (rechecking collisions to eliminate TOCTOU).
        if !manifest.runtime.provide.is_empty() {
            let mut services = self.provided_services.write().await;
            for svc in &manifest.runtime.provide {
                if let Some(existing) = services.get(svc)
                    && existing.plugin_id != plugin_id
                    && existing.role == PluginRole::Host
                {
                    let _ = instance.shutdown().await;
                    return Err(PluginError::PrivilegedServiceViolation {
                        service: svc.clone(),
                        plugin_id: plugin_id.clone(),
                        reason: format!(
                            "cannot replace active host service provided by '{}'",
                            existing.plugin_id
                        ),
                    });
                }
            }
            for svc in &manifest.runtime.provide {
                services.insert(
                    svc.clone(),
                    ProvidedServiceRecord {
                        plugin_id: plugin_id.clone(),
                        role: effective_role,
                        fiber_id,
                    },
                );
            }
            let cleanup_services = self.provided_services.clone();
            let provided_names = manifest.runtime.provide.clone();
            fiber.on_dispose_async(move || async move {
                let mut guard = cleanup_services.write().await;
                for svc in provided_names {
                    if guard.get(&svc).is_some_and(|r| r.fiber_id == fiber_id) {
                        guard.remove(&svc);
                    }
                }
            })?;
        }

        // 6. Atomic swap + clean teardown of the previous fiber (if any).
        let old = {
            let mut active = self.active.write().await;
            active.insert(
                plugin_id.clone(),
                ActivePlugin {
                    mcp_queue,
                    manifest: manifest.clone(),
                    hash,
                    role: effective_role,
                    role_override,
                    runtime_dir,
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
                "project_path": self.project_key,
                "plugin_id": plugin_id,
                "version": manifest.plugin.version,
                "role": effective_role,
                "provide": manifest.runtime.provide,
                "snapshot_id": snapshot_id,
            }),
        ));

        Ok(ReloadOutcome::Active {
            plugin_id,
            version: manifest.plugin.version,
            snapshot_id,
        })
    }

    // Always target the pending replacement first. Even with no caller-supplied
    // pin, approval must not silently pick up edits to the active directory.
    async fn review_target(&self, plugin_id: &str) -> Result<(PathBuf, Option<PluginRole>, String)> {
        let pending = self.pending_dirs.read().await.get(plugin_id).cloned();
        if let Some(entry) = pending {
            return Ok((entry.dir, entry.role_override, entry.hash));
        }
        let active = self.active.read().await;
        let p = active.get(plugin_id)
            .ok_or_else(|| PluginError::NotFound(format!("plugin '{plugin_id}'")))?;
        Ok((p.dir.clone(), p.role_override, p.hash.clone()))
    }

    /// Explicit reload reviews local edits, not the initial project lockfile.
    pub async fn reload(&self, plugin_id: &str) -> Result<ReloadOutcome> {
        let (dir, role_override, _) = self.review_target(plugin_id).await?;
        self.mount_project_plugin(&dir, role_override, plugin_id, None)
            .await
    }

    async fn check_service_and_command_collisions(
        &self,
        plugin_id: &str,
        effective_role: PluginRole,
        manifest: &PluginManifest,
    ) -> Result<()> {
        let services = self.provided_services.read().await;
        for svc in &manifest.runtime.provide {
            if is_privileged_host_service(svc) && effective_role != PluginRole::Host {
                return Err(PluginError::PrivilegedServiceViolation {
                    service: svc.clone(),
                    plugin_id: plugin_id.to_string(),
                    reason: "privileged host service requires role = \"host\"".into(),
                });
            }
            if let Some(existing) = services.get(svc)
                && existing.plugin_id != plugin_id
                && existing.role == PluginRole::Host
            {
                return Err(PluginError::PrivilegedServiceViolation {
                    service: svc.clone(),
                    plugin_id: plugin_id.to_string(),
                    reason: format!(
                        "cannot replace active host service provided by '{}'",
                        existing.plugin_id
                    ),
                });
            }
        }
        drop(services);

        let active = self.active.read().await;
        for cmd in &manifest.commands {
            for (other_id, other) in active.iter() {
                if other_id != plugin_id
                    && other.manifest.commands.iter().any(|c| c.name == cmd.name)
                {
                    return Err(PluginError::DuplicateCommand {
                        command: cmd.name.clone(),
                        existing_plugin: other_id.clone(),
                    });
                }
            }
        }
        Ok(())
    }

    /// Persist user approval for Tier 2 capabilities (and hash-bound trust) in `GlobalStore`
    /// and immediately mount/reload the plugin.
    pub async fn approve(
        &self,
        plugin_id: &str,
        caps: &[Capability],
        granted_by: &str,
    ) -> Result<ReloadOutcome> {
        self.approve_checked(plugin_id, caps, granted_by, None)
            .await
    }

    pub async fn approve_checked(
        &self,
        plugin_id: &str,
        caps: &[Capability],
        granted_by: &str,
        expected_sha256: Option<&str>,
    ) -> Result<ReloadOutcome> {
        let (dir, role, hash) = self.review_target(plugin_id).await?;
        if expected_sha256.is_some_and(|pin| pin != hash) {
            return Err(PluginError::InvalidArguments {
                command: "plugin.approve".into(),
                errors: vec!["expected_sha256 does not match reviewed bundle".into()],
            });
        }
        self.mount(
            dir,
            role,
            Some(plugin_id),
            Some(&hash),
            Some(Approval {
                caps,
                granted_by,
                pinned: expected_sha256.is_some(),
            }),
        )
        .await
    }

    /// Restore the immediately preceding snapshot from `libSQL` and hot-swap back to it,
    /// preserving the plugin's effective role.
    pub async fn rollback(&self, plugin_id: &str) -> Result<ReloadOutcome> {
        let (dir, role) = {
            let active = self.active.read().await;
            active
                .get(plugin_id)
                .map(|p| (p.dir.clone(), p.role))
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
        let role_override = (role == PluginRole::Host).then_some(PluginRole::Host);
        self.mount_or_reload_with_role(dir, role_override).await
    }

    /// Execute a command exposed by any currently active plugin, validating arguments
    /// against `CommandSpec::input_schema` and verifying `required_capabilities` before dispatch.
    pub async fn call_command(&self, command: &str, args: Value) -> Result<Value> {
        self.dispatch(None, command, args).await
    }

    async fn dispatch(&self, provider: Option<FiberId>, command: &str, args: Value) -> Result<Value> {
        let (plugin_id, spec, instance, queue) = {
            let active = self.active.read().await;
            active
                .values()
                .filter(|p| provider.is_none_or(|id| id == p.fiber.id()))
                .find_map(|p| {
                    p.manifest
                        .commands
                        .iter()
                        .find(|c| c.name == command)
                        .map(|c| (
                            p.manifest.plugin.id.clone(),
                            c.clone(),
                            p.instance.clone(),
                            p.mcp_queue.clone(),
                        ))
                })
                .ok_or_else(|| PluginError::NotFound(format!("command '{command}'")))?
        };

        // 1. Validate arguments against declared JSON Schema before invoking plugin.
        if let Some(schema) = &spec.input_schema
            && let Err(errors) = validate_json_schema(schema, &args)
        {
            return Err(PluginError::InvalidArguments {
                command: command.to_string(),
                errors,
            });
        }

        let _permit = match &queue {
            Some(lock) => Some(lock.lock().await),
            None => None,
        };
        // 2. Verify any Tier 2 command-level required capabilities are granted in GlobalStore.
        if !spec.required_capabilities.is_empty() {
            let granted = self
                .global_store
                .list_grants(&self.project_key, &plugin_id)
                .await?;
            for cap in &spec.required_capabilities {
                if cap.tier() == ConsequenceTier::Tier2ApprovalRequired && !granted.contains(cap) {
                    return Err(PluginError::MissingCapability {
                        command: command.to_string(),
                        capability: cap.clone(),
                    });
                }
            }
        }

        // Don't let a command queued behind another call outlive its generation.
        let current = || async {
            self.active.read().await.get(&plugin_id).is_some_and(|p| {
                Arc::ptr_eq(&p.instance, &instance) && p.available()
            })
        };
        if !current().await {
            return Err(PluginError::NotFound(format!("command '{command}'")));
        }
        let Some(remote) = command.strip_prefix(&format!("mcp:{plugin_id}:")) else {
            return instance.call_command(command, args).await;
        };
        let result = instance.call_command(remote, args).await?;
        if !current().await {
            return Err(PluginError::Protocol {
                plugin_id,
                message: "MCP provider retired during call; effects may have occurred".into(),
            });
        }
        if result["isError"] != true && let Some(schema) = &spec.output_schema {
            validate_json_schema(schema, &result["structuredContent"]).map_err(|errors| {
                PluginError::Protocol { plugin_id, message: errors.join("; ") }
            })?;
        }
        Ok(result)
    }

    /// Execute a command directly on the active plugin providing `service_name`
    /// (prevents command-name hijacking across plugins for kernel-internal service calls).
    pub async fn call_service_command(
        &self,
        service_name: &str,
        command: &str,
        args: Value,
    ) -> Result<Value> {
        let provider = {
            let services = self.live_services().await;
            services
                .get(service_name)
                .map(|rec| rec.fiber_id)
                .ok_or_else(|| {
                    PluginError::Core(bridle_core::KernelError::MissingService(
                        service_name.to_string(),
                    ))
                })?
        };

        self.dispatch(Some(provider), command, args).await
    }

    /// List currently active plugin IDs and versions.
    pub async fn list_active(&self) -> Vec<(String, String)> {
        self.active
            .read()
            .await
            .values()
            .filter(|p| p.available())
            .map(|p| (p.manifest.plugin.id.clone(), p.manifest.plugin.version.clone()))
            .collect()
    }

    /// List all commands exposed by active plugins with their JSON Schemas and required capabilities.
    pub async fn list_commands(&self) -> Vec<CommandCatalogEntry> {
        self.catalog(false).await
    }

    /// Candidates only; exporters must still enforce their own run allowlist.
    /// Exclude all MCP origins, including manually declared legacy commands.
    pub async fn mcp_export_candidates(&self) -> Vec<CommandCatalogEntry> {
        self.catalog(true).await
    }

    async fn catalog(&self, exporting: bool) -> Vec<CommandCatalogEntry> {
        let active = self.active.read().await;
        let mut out = Vec::new();
        for p in active.values() {
            if !p.available()
                || (exporting && p.manifest.runtime.kind == RuntimeKind::McpStdio)
            {
                continue;
            }
            for c in &p.manifest.commands {
                out.push(CommandCatalogEntry {
                    plugin_id: p.manifest.plugin.id.clone(),
                    name: c.name.clone(),
                    description: c.description.clone(),
                    input_schema: c.input_schema.clone(),
                    output_schema: c.output_schema.clone(),
                    required_capabilities: c.required_capabilities.clone(),
                });
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    // Retain failed generations for inspection/reload, not for injection.
    async fn live_services(&self) -> HashMap<String, ProvidedServiceRecord> {
        let mut services = self.provided_services.read().await.clone();
        let active = self.active.read().await;
        services.retain(|_, rec| {
            active.get(&rec.plugin_id).is_some_and(|p| {
                p.fiber.id() == rec.fiber_id && p.available()
            })
        });
        services
    }

    /// List all services currently provided by active plugins in this project context.
    pub async fn list_services(&self) -> Vec<ServiceCatalogEntry> {
        let services = self.live_services().await;
        let mut out: Vec<ServiceCatalogEntry> = services
            .iter()
            .map(|(service, rec)| ServiceCatalogEntry {
                service: service.clone(),
                plugin_id: rec.plugin_id.clone(),
                role: rec.role,
                privileged: is_privileged_host_service(service),
            })
            .collect();
        out.sort_by(|a, b| a.service.cmp(&b.service));
        out
    }

    /// Resolve the safe, canonicalized static assets directory for an active `static-assets` plugin.
    pub async fn assets_dir_for(&self, plugin_id: &str) -> Option<PathBuf> {
        let active = self.active.read().await;
        let p = active.get(plugin_id)?;
        if p.manifest.runtime.kind != RuntimeKind::StaticAssets {
            return None;
        }
        resolve_safe_assets_dir(&p.runtime_dir, p.manifest.runtime.assets_dir.as_deref()).ok()
    }

    /// Inspect an active plugin's files, grants, and latest snapshot (used by agents before mutating).
    pub async fn inspect(&self, plugin_id: &str) -> Result<PluginInspection> {
        let (version, dir, active_sha256) = {
            let active = self.active.read().await;
            let p = active
                .get(plugin_id)
                .ok_or_else(|| PluginError::NotFound(format!("active plugin '{plugin_id}'")))?;
            (p.manifest.plugin.version.clone(), p.dir.clone(), p.hash.clone())
        };

        let (files, _) = bundle_plugin_dir(&dir)?;
        let grants = self
            .global_store
            .list_grants(&self.project_key, plugin_id)
            .await?;
        let latest_snapshot_id = self
            .store
            .latest_snapshot(plugin_id)
            .await?
            .map(|s| s.id);

        Ok(PluginInspection {
            plugin_id: plugin_id.to_string(),
            active_sha256,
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
        let (dir, role) = {
            let active = self.active.read().await;
            active
                .get(plugin_id)
                .map(|p| (p.dir.clone(), p.role))
                .ok_or_else(|| PluginError::NotFound(format!("active plugin '{plugin_id}'")))?
        };

        // Spec §6: autonomous mutation of `role = "host"` plugins is forbidden.
        if role == PluginRole::Host {
            return Err(PluginError::PrivilegedServiceViolation {
                service: "plugin.mutate".into(),
                plugin_id: plugin_id.to_string(),
                reason: "host plugins cannot be mutated via plugin.mutate".into(),
            });
        }

        // Validate every patch path BEFORE touching staging or live directories.
        for rel in patches.keys() {
            validate_relative_bundle_path(rel)?;
        }

        // 1. Copy current plugin files + apply patches into an isolated temp staging directory.
        let (mut staged_files, _) = bundle_plugin_dir(&dir)?;
        for (rel, content) in patches {
            staged_files.insert(rel, content);
        }

        let staging = tempfile::tempdir()?;
        restore_plugin_files(staging.path(), &staged_files)?;

        // 2. Check privilege, collision, and inject rules BEFORE writing live files.
        let (staged_manifest, _) = PluginManifest::load_from_dir(staging.path())?;
        if staged_manifest.plugin.id != plugin_id {
            return Err(PluginError::InvalidManifest {
                plugin_id: plugin_id.to_string(),
                reason: format!(
                    "mutation cannot rename plugin.id from '{plugin_id}' to '{}'",
                    staged_manifest.plugin.id
                ),
            });
        }
        let staged_role = staged_manifest.effective_role(None);
        if staged_role == PluginRole::Host || staged_manifest.provides_privileged_service() {
            return Err(PluginError::PrivilegedServiceViolation {
                service: staged_manifest
                    .runtime
                    .provide
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "host".into()),
                plugin_id: plugin_id.to_string(),
                reason: "plugin.mutate cannot promote a plugin to host role or claim privileged services".into(),
            });
        }
        self.check_service_and_command_collisions(plugin_id, staged_role, &staged_manifest)
            .await?;

        // Verify `inject` dependencies BEFORE writing live files.
        {
            let services = self.live_services().await;
            for dep in &staged_manifest.runtime.inject {
                if !self.project_ctx.has_service(dep) && !services.contains_key(dep) {
                    return Err(PluginError::Core(bridle_core::KernelError::MissingService(
                        dep.clone(),
                    )));
                }
            }
        }

        // 3. Dry-run validate — NEVER execute unsandboxed stdio code whose staged hash
        // is not yet trusted in GlobalStore!
        let (_, staged_hash) = bundle_plugin_dir(staging.path())?;
        let is_stdio = matches!(
            staged_manifest.runtime.kind,
            RuntimeKind::RpcStdio | RuntimeKind::McpStdio
        );
        let staged_trusted = if is_stdio {
            self.global_store
                .is_plugin_bundle_trusted(
                    &self.project_key,
                    plugin_id,
                    &staged_hash,
                    &staged_manifest.runtime.provide,
                )
                .await?
        } else {
            true
        };

        if staged_trusted {
            let granted = self
                .global_store
                .list_grants(&self.project_key, plugin_id)
                .await?;
            let report = validate_plugin_dir(staging.path(), &granted).await;
            if !report.valid {
                return Ok(MutationOutcome::ValidationFailed { report });
            }
        }

        // 4. Apply validated files to the real plugin directory and run blue/green reload.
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
