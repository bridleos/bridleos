use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use bridle_core::{Capability, Context, Event, PluginRole};
use bridle_intel::{
    Embedder, HybridClassifier, LocalHashEmbedder, ModelRouter, NeedlePredictor,
    compact_recent_turns,
};
use bridle_plugin::{
    Lockfile, PluginManager, PluginManifest, ProcessSupervisor, ProjectManifest, ReloadOutcome,
    bundle_plugin_dir, plugin_contract, validate_plugin_id,
};
use bridle_rpc::{RpcRequest, RpcResponse};
use bridle_store::{GlobalStore, ProjectStore};
use bridle_surface::{SurfaceConfig, SurfaceHandle, start_surface};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{RwLock, watch};
use tracing::{error, info, warn};

mod bridge;
mod codex;
mod control;
mod learning;
mod provider;
mod session;
mod view;

const MAX_BUFFERED_EVENTS: usize = 1000;

#[derive(Debug, Clone, serde::Serialize)]
struct SequencedEvent {
    seq: u64,
    topic: String,
    source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_path: Option<String>,
    payload: Value,
}

struct EventLog {
    next_seq: AtomicU64,
    events: RwLock<VecDeque<SequencedEvent>>,
}

impl EventLog {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            next_seq: AtomicU64::new(1),
            events: RwLock::new(VecDeque::with_capacity(MAX_BUFFERED_EVENTS)),
        })
    }

    async fn push(&self, ev: Event) -> SequencedEvent {
        let mut guard = self.events.write().await;
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let project_path = ev
            .payload
            .get("project_path")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let item = SequencedEvent {
            seq,
            topic: ev.topic,
            source: ev.source,
            project_path,
            payload: ev.payload,
        };
        if guard.len() >= MAX_BUFFERED_EVENTS {
            guard.pop_front();
        }
        guard.push_back(item.clone());
        item
    }

    async fn list(
        &self,
        after_seq: u64,
        topic_prefix: &str,
        project_filter: Option<&str>,
        limit: usize,
    ) -> (Vec<SequencedEvent>, u64) {
        let guard = self.events.read().await;
        let latest_seq = guard.back().map_or(0, |e| e.seq);
        let items = guard
            .iter()
            .filter(|e| {
                e.seq > after_seq
                    && e.topic.starts_with(topic_prefix)
                    && match project_filter {
                        Some(pf) => e.project_path.as_deref().is_none_or(|p| p == pf),
                        None => true,
                    }
            })
            .take(limit)
            .cloned()
            .collect();
        (items, latest_seq)
    }
}

struct ActiveRunHandle {
    cancel_tx: watch::Sender<bool>,
    join: tokio::task::JoinHandle<()>,
}

struct MountedProject {
    learning_admin: Arc<tokio::sync::Mutex<()>>,
    lockfile: Option<Lockfile>,
    session_id: String,
    initial_cursor: u64,
    name: String,
    manifest: ProjectManifest,
    project_ctx: Context,
    store: Arc<ProjectStore>,
    plugins: Arc<PluginManager>,
    supervisor: Arc<ProcessSupervisor>,
    api_surface: Arc<RwLock<Option<SurfaceHandle>>>,
    view: Arc<RwLock<view::Editor>>,
    active_runs: Arc<RwLock<HashMap<String, ActiveRunHandle>>>,
}

/// Core state owned by `bridled`.
pub struct Daemon {
    codex: Option<Arc<codex::Core>>,
    view_db: PathBuf,
    _temporary_views: Option<tempfile::TempDir>,
    root_ctx: Context,
    global_store: Arc<GlobalStore>,
    embedder: LocalHashEmbedder,
    router: ModelRouter,
    needle: NeedlePredictor,
    started_at: Instant,
    projects: RwLock<HashMap<PathBuf, MountedProject>>,
    lifecycle: session::Lifecycle,
    event_log: Arc<EventLog>,
    socket_path: RwLock<Option<PathBuf>>,
    shutdown_tx: watch::Sender<bool>,
}

impl Daemon {
    fn spawn_event_collector(root_ctx: &Context, event_log: Arc<EventLog>) {
        let mut sub = root_ctx.subscribe("");
        tokio::spawn(async move {
            while let Some(ev) = sub.recv().await {
                event_log.push(ev).await;
            }
        });
    }

    pub async fn new(global_db_path: impl AsRef<Path>) -> Result<Arc<Self>, String> {
        let global_store = Arc::new(
            GlobalStore::open(&global_db_path)
                .await
                .map_err(|e| e.to_string())?,
        );
        let (shutdown_tx, _) = watch::channel(false);
        let root_ctx = Context::root();
        let event_log = EventLog::new();
        Self::spawn_event_collector(&root_ctx, event_log.clone());
        Ok(Arc::new(Self {
            root_ctx,
            global_store,
            view_db: global_db_path.as_ref().canonicalize().map_err(|e| e.to_string())?,
            _temporary_views: None,
            codex: None,
            embedder: LocalHashEmbedder,
            router: ModelRouter::new(Arc::new(HybridClassifier::from_env())),
            lifecycle: session::Lifecycle::default(),
            needle: NeedlePredictor::default(),
            started_at: Instant::now(),
            projects: RwLock::new(HashMap::new()),
            event_log,
            socket_path: RwLock::new(None),
            shutdown_tx,
        }))
    }

    pub async fn new_in_memory() -> Result<Arc<Self>, String> {
        let views = tempfile::tempdir().map_err(|e| e.to_string())?;
        let global_store = Arc::new(
            GlobalStore::open_in_memory()
                .await
                .map_err(|e| e.to_string())?,
        );
        let (shutdown_tx, _) = watch::channel(false);
        let root_ctx = Context::root();
        let event_log = EventLog::new();
        Self::spawn_event_collector(&root_ctx, event_log.clone());
        Ok(Arc::new(Self {
            root_ctx,
            global_store,
            view_db: views.path().join("test.db"),
            _temporary_views: Some(views),
            codex: None,
            embedder: LocalHashEmbedder,
            router: ModelRouter::new(Arc::new(HybridClassifier::offline_only())),
            lifecycle: session::Lifecycle::default(),
            needle: NeedlePredictor::default(),
            started_at: Instant::now(),
            projects: RwLock::new(HashMap::new()),
            event_log,
            socket_path: RwLock::new(None),
            shutdown_tx,
        }))
    }

    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub async fn shutdown_all(&self) {
        *self.lifecycle.closed.write().await = true;
        let projects: Vec<MountedProject> = {
            let mut guard = self.projects.write().await;
            guard.drain().map(|(_, v)| v).collect()
        };
        for p in projects {
            let handles: Vec<ActiveRunHandle> = p
                .active_runs
                .write()
                .await
                .drain()
                .map(|(_, h)| h)
                .collect();
            for h in handles {
                let _ = h.cancel_tx.send(true);
                let _ = tokio::time::timeout(std::time::Duration::from_secs(3), h.join).await;
            }
            if let Some(surf) = p.api_surface.write().await.take() {
                surf.shutdown();
            }
            p.supervisor.stop_all().await;
            p.plugins.dispose_all().await;
            p.project_ctx.dispose().await;
        }
        self.root_ctx.dispose().await;
    }

    /// Dispatch a single JSON-RPC 2.0 request.
    pub async fn handle_request(&self, req: RpcRequest) -> RpcResponse {
        match self.dispatch(&req.method, req.params).await {
            Ok(val) => RpcResponse::ok(req.id, val),
            Err((code, msg)) => RpcResponse::err(req.id, code, msg),
        }
    }

    async fn dispatch(&self, method: &str, params: Value) -> Result<Value, (i64, String)> {
        match method {
            "daemon.status" => self.handle_status().await,
            "daemon.shutdown" => {
                let _ = self.shutdown_tx.send(true);
                Ok(json!({ "shutting_down": true }))
            }
            "project.attach" | "project.mount" | "project.unmount" => {
                let closed = self.lifecycle.closed.read().await;
                if *closed {
                    return Err((-32000, "daemon shutting down".into()));
                }
                let path = canonical_project_path(&params)?;
                let _guard = self.lifecycle.lock(&path).await;
                match method {
                    "project.attach" => self.attach(path, params).await,
                    "project.mount" => self.handle_mount(path).await,
                    _ => self.handle_unmount(path).await,
                }
            }
            "plugin.list" => self.handle_plugin_list(params).await,
            "plugin.reload" => self.handle_plugin_reload(params).await,
            "plugin.approve" => self.handle_plugin_approve(params).await,
            "plugin.rollback" => self.handle_plugin_rollback(params).await,
            "plugin.inspect" => self.handle_plugin_inspect(params).await,
            "plugin.mutate" => self.handle_plugin_mutate(params).await,
            "plugin.contract" => Ok(plugin_contract()),
            "plugin.assets_dir" => self.handle_plugin_assets_dir(params).await,
            "command.list" => self.handle_command_list(params).await,
            "command.run" => self.handle_command_run(params).await,
            "service.list" => self.handle_service_list(params).await,
            "events.list" => self.handle_events_list(params).await,
            "events.emit" => self.handle_events_emit(params).await,
            "api.start" => self.handle_api_start(params).await,
            "api.stop" => self.handle_api_stop(params).await,
            "api.info" => self.handle_api_info(params).await,
            "learning.reflect" | "learning.preferences" => self.reflect(method, params).await,
            "control.propose" | "control.confirm" | "control.decline" => self.control(method, params).await,
            "control.current" | "context.current" | "context.publish" | "songbook.open" | "song.preview" | "preview.pending" | "preview.applied" => {
                self.handle_view(method, params).await
            }
            "agent.start" => self.handle_agent_start(params).await,
            "agent.list" => self.handle_agent_list(params).await,
            "agent.status" => self.handle_agent_status(params).await,
            "agent.result" => self.handle_agent_result(params).await,
            "agent.events" => self.handle_agent_events(params).await,
            "agent.cancel" => self.handle_agent_cancel(params).await,
            "agent.approve" | "agent.resume" => self.handle_agent_approve(params).await,
            "agent.deny" => self.handle_agent_deny(params).await,
            "memory.compact" => self.handle_memory_compact(params).await,
            "memory.search" => self.handle_memory_search(params).await,
            "intel.route" => self.handle_intel_route(params).await,
            "learning.inspect" | "learning.configure" | "learning.delete" | "learning.feedback" => self.learning(method, params).await,
            "trace.predict" => self.handle_trace_predict(params).await,
            "trace.feedback" => self.handle_trace_feedback(params).await,
            "trace.export" => self.handle_trace_export(params).await,
            "rhythm.summary" => self.handle_rhythm_summary(params).await,
            "adapter.list" => self.handle_adapter_list(params).await,
            "adapter.activate" => self.handle_adapter_activate(params).await,
            "process.start" => self.handle_process_start(params).await,
            "process.stop" => self.handle_process_stop(params).await,
            "process.list" => self.handle_process_list(params).await,
            _ => Err((-32601, format!("unknown method: {method}"))),
        }
    }

    async fn handle_status(&self) -> Result<Value, (i64, String)> {
        let projects = self.projects.read().await;
        let mut mounted = Vec::new();
        for (path, proj) in projects.iter() {
            let plugins = proj
                .plugins
                .list_active()
                .await
                .into_iter()
                .map(|(id, version)| json!({ "id": id, "version": version }))
                .collect::<Vec<_>>();
            mounted.push(json!({
                "name": proj.name,
                "path": path.display().to_string(),
                "plugins": plugins,
            }));
        }
        Ok(json!({
            "uptime_secs": self.started_at.elapsed().as_secs(),
            "mounted_projects": mounted,
        }))
    }

    async fn handle_mount(&self, path: PathBuf) -> Result<Value, (i64, String)> {
        let (manifest, manifest_path) = ProjectManifest::load_from_dir(&path)
            .map_err(|e| (-32000, format!("failed to load project manifest: {e}")))?;
        let project_name = manifest.display_name().to_string();

        // Unmount previous instance if already mounted at this path.
        if self.projects.read().await.contains_key(&path) {
            self.handle_unmount(path.clone()).await?;
        }

        let bridle_dir = path.join(".bridle");
        std::fs::create_dir_all(&bridle_dir)
            .map_err(|e| (-32000, format!("failed to create {}: {e}", bridle_dir.display())))?;
        let db_path = bridle_dir.join("state.db");
        let store = Arc::new(
            ProjectStore::open(&db_path)
                .await
                .map_err(|e| (-32000, e.to_string()))?,
        );

        self.global_store
            .upsert_project(&project_name, &path.display().to_string(), &project_name)
            .await
            .map_err(|e| (-32000, e.to_string()))?;

        let project_ctx = self
            .root_ctx
            .fork(format!("project:{project_name}"))
            .map_err(|e| (-32000, e.to_string()))?;
        let manager = Arc::new(PluginManager::new(
            project_ctx.clone(),
            store.clone(),
            self.global_store.clone(),
            path.display().to_string(),
        ));
        let supervisor = Arc::new(ProcessSupervisor::new(project_ctx.clone()));

        let lockfile_path = path.join(bridle_plugin::LOCKFILE_NAME);
        let lockfile = if lockfile_path.is_file() {
            Some(
                Lockfile::load(&lockfile_path)
                    .map_err(|e| (-32000, format!("invalid bridle.lock: {e}")))?,
            )
        } else {
            None
        };

        // Resolve plugin dirs, validate IDs + lockfile digests, and sort in `provide` -> `inject` order.
        let mut prepared: Vec<(&bridle_plugin::ProjectPluginRef, PathBuf, Option<PluginManifest>, Option<String>)> = Vec::new();
        for pref in manifest.plugins.iter().filter(|p| p.enabled) {
            if let Err(err) = validate_plugin_id(&pref.id) {
                prepared.push((pref, PathBuf::new(), None, Some(err.to_string())));
                continue;
            }
            let materialized = path.join(bridle_plugin::PLUGINS_DIR_NAME).join(&pref.id);
            let plugin_dir = if materialized.join("plugin.toml").is_file() {
                materialized
            } else if pref.source.starts_with('/') {
                PathBuf::from(&pref.source)
            } else {
                path.join(&pref.source)
            };

            match PluginManifest::load_from_dir(&plugin_dir) {
                Ok((pm, _)) => {
                    if pm.plugin.id != pref.id {
                        prepared.push((
                            pref,
                            plugin_dir,
                            None,
                            Some(format!(
                                "manifest plugin.id '{}' does not match bridle.toml id '{}'",
                                pm.plugin.id, pref.id
                            )),
                        ));
                        continue;
                    }
                    prepared.push((pref, plugin_dir, Some(pm), None));
                }
                Err(err) => prepared.push((pref, plugin_dir, None, Some(err.to_string()))),
            }
        }

        // Stable topological sort: mount providers before their `inject` consumers.
        let ordered = topo_sort_plugins(prepared);

        let mut results = Vec::new();
        for (pref, plugin_dir, _pm, pre_err) in ordered {
            if let Some(err_msg) = pre_err {
                results.push(json!({
                    "plugin_id": pref.id,
                    "status": "failed",
                    "error": err_msg,
                }));
                continue;
            }
            let role_override = (pref.role == PluginRole::Host).then_some(PluginRole::Host);
            let pin = lockfile.as_ref().and_then(|lf| lf.get(&pref.id))
                .map(|p| p.sha256.as_str());
            match manager.mount_project_plugin(&plugin_dir, role_override, &pref.id, pin).await {
                Ok(ReloadOutcome::Active {
                    plugin_id,
                    version,
                    snapshot_id,
                }) => results.push(json!({
                    "plugin_id": plugin_id,
                    "status": "active",
                    "version": version,
                    "snapshot_id": snapshot_id,
                })),
                Ok(ReloadOutcome::PendingApproval { plugin_id, pending }) => results.push(json!({
                    "plugin_id": plugin_id,
                    "status": "pending_approval",
                    "pending": pending,
                })),
                Err(err) => results.push(json!({
                    "plugin_id": pref.id,
                    "status": "failed",
                    "error": err.to_string(),
                })),
            }
        }

        // Check `[policy].require_services` against active providers + kernel context.
        let active_services = manager.list_services().await;
        let missing_required_services: Vec<String> = manifest
            .policy
            .require_services
            .iter()
            .filter(|req| {
                !project_ctx.has_service(req)
                    && !active_services.iter().any(|s| &s.service == *req)
            })
            .cloned()
            .collect();

        self.projects.write().await.insert(
            path.clone(),
            MountedProject {
                lockfile,
                learning_admin: Arc::default(),
                session_id: session::new_id(),
                initial_cursor: self.event_log.next_seq.load(Ordering::Relaxed) - 1,
                name: project_name.clone(),
                manifest,
                project_ctx,
                store,
                plugins: manager,
                supervisor,
                api_surface: Arc::default(),
                view: Arc::default(),
                active_runs: Arc::new(RwLock::new(HashMap::new())),
            },
        );

        Ok(json!({
            "project": project_name,
            "path": path.display().to_string(),
            "manifest": manifest_path.display().to_string(),
            "plugins": results,
            "missing_required_services": missing_required_services,
        }))
    }

    async fn handle_unmount(&self, path: PathBuf) -> Result<Value, (i64, String)> {
        let removed = self.projects.write().await.remove(&path);
        match removed {
            Some(proj) => {
                let handles: Vec<ActiveRunHandle> = proj
                    .active_runs
                    .write()
                    .await
                    .drain()
                    .map(|(_, h)| h)
                    .collect();
                for h in handles {
                    let _ = h.cancel_tx.send(true);
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(3), h.join).await;
                }
                if let Some(surf) = proj.api_surface.write().await.take() {
                    surf.shutdown();
                }
                proj.supervisor.stop_all().await;
                proj.plugins.dispose_all().await;
                proj.project_ctx.dispose().await;
                Ok(json!({ "unmounted": proj.name, "path": path.display().to_string() }))
            }
            None => Err((-32004, format!("project not mounted: {}", path.display()))),
        }
    }

    async fn handle_plugin_list(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let list = proj
            .plugins
            .list_active()
            .await
            .into_iter()
            .map(|(id, version)| json!({ "id": id, "version": version }))
            .collect::<Vec<_>>();
        Ok(json!({ "plugins": list }))
    }

    async fn handle_plugin_reload(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let plugin_id = require_str(&params, "plugin_id")?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let outcome = proj
            .plugins
            .reload(plugin_id)
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        Ok(outcome_to_json(outcome))
    }

    async fn handle_plugin_approve(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let plugin_id = require_str(&params, "plugin_id")?;
        let expected_sha256 = match params.get("expected_sha256") {
            None => None,
            Some(Value::String(pin))
                if pin.len() == 64 && pin.bytes().all(|b| b.is_ascii_hexdigit()) => {
                    Some(pin.to_ascii_lowercase())
                }
            _ => return Err((-32602, "expected_sha256 must be 64 hexadecimal digits".into())),
        };
        let caps: Vec<Capability> = serde_json::from_value(
            params
                .get("capabilities")
                .cloned()
                .unwrap_or_else(|| json!([])),
        )
        .map_err(|e| (-32602, format!("invalid capabilities: {e}")))?;

        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let outcome = proj
            .plugins
            .approve_checked(plugin_id, &caps, "user", expected_sha256.as_deref())
            .await
            .map_err(|e| (-32000, e.to_string()))?;

        // Retry any previously stranded `inject` consumers in this project now that a provider is active.
        if matches!(outcome, ReloadOutcome::Active { .. }) {
            let active_ids: Vec<String> = proj
                .plugins
                .list_active()
                .await
                .into_iter()
                .map(|(id, _)| id)
                .collect();
            for pref in proj.manifest.plugins.iter().filter(|p| p.enabled) {
                if active_ids.contains(&pref.id) {
                    continue;
                }
                let materialized = path.join(bridle_plugin::PLUGINS_DIR_NAME).join(&pref.id);
                let plugin_dir = if materialized.join("plugin.toml").is_file() {
                    materialized
                } else if pref.source.starts_with('/') {
                    PathBuf::from(&pref.source)
                } else {
                    path.join(&pref.source)
                };
                let role_override = (pref.role == PluginRole::Host).then_some(PluginRole::Host);
                let pin = proj.lockfile.as_ref().and_then(|lf| lf.get(&pref.id))
                    .map(|p| p.sha256.as_str());
                let _ = proj
                    .plugins
                    .mount_project_plugin(&plugin_dir, role_override, &pref.id, pin)
                    .await;
            }
        }

        Ok(outcome_to_json(outcome))
    }

    async fn handle_plugin_rollback(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let plugin_id = require_str(&params, "plugin_id")?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let outcome = proj
            .plugins
            .rollback(plugin_id)
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        sync_lockfile_entry(&path, plugin_id);
        Ok(outcome_to_json(outcome))
    }

    async fn handle_api_start(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let socket_path = self
            .socket_path
            .read()
            .await
            .clone()
            .ok_or_else(|| (-32000, "daemon is not serving a Unix socket".to_string()))?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;

        // Fail-closed: require an active approved `api.service` host plugin.
        let has_api_service = proj
            .plugins
            .list_services()
            .await
            .iter()
            .any(|s| s.service == "api.service");
        if !has_api_service {
            return Err((
                -32000,
                "cannot start api.service: no active approved 'api.service' host plugin".into(),
            ));
        }

        let web_cfg = proj.manifest.surface.web.as_ref();
        let bind_addr = params
            .get("bind")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .or_else(|| web_cfg.map(|w| w.bind.clone()))
            .unwrap_or_else(|| "127.0.0.1:0".into());

        let ui_dir = if let Some(explicit) = params.get("ui_dir").and_then(Value::as_str) {
            Some(PathBuf::from(explicit))
        } else if let Some(ui_plugin) = web_cfg.and_then(|w| w.ui_plugin.as_deref()) {
            proj.plugins.assets_dir_for(ui_plugin).await
        } else {
            None
        };

        let editor = web_cfg.and_then(|w| w.ui_plugin.as_deref()) == Some("songbook-web");
        if editor && (ui_dir.is_none() || params.get("ui_dir").is_some()) {
            return Err((-32000, "songbook-web requires its mounted assets".into()));
        }
        let mut gateway = proj.api_surface.write().await;
        if let Some(prev) = gateway.take() {
            prev.shutdown();
        }
        proj.view.write().await.reset();
        let config = SurfaceConfig {
            socket_path,
            project_path: path.clone(),
            ui_dir,
            bind_addr,
            allow_non_loopback: false,
            auth_token: None,
        };
        let handle = if editor {
            bridle_surface::start_view(config, view::METHODS).await
        } else {
            start_surface(config).await
        }
        .map_err(|e| (-32000, format!("failed to start api.service: {e}")))?;

        let resp = json!({
            "running": true,
            "addr": handle.addr.to_string(),
            "url": handle.url,
            "token": handle.token,
        });
        *gateway = Some(handle);
        Ok(resp)
    }

    async fn handle_api_stop(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let stopped = if let Some(surf) = proj.api_surface.write().await.take() {
            surf.shutdown();
            true
        } else {
            false
        };
        Ok(json!({ "stopped": stopped }))
    }

    async fn handle_api_info(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let guard = proj.api_surface.read().await;
        match guard.as_ref() {
            Some(h) => Ok(json!({
                "running": true,
                "addr": h.addr.to_string(),
                "url": h.url,
            })),
            None => Ok(json!({ "running": false })),
        }
    }

    async fn handle_agent_start(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let objective = require_str(&params, "objective")?.to_string();

        // Security: never allow untrusted RPC callers to supply arbitrary runner/verify argv.
        if params.get("runner_cmd").is_some() || params.get("verify_cmd").is_some() {
            return Err((
                -32602,
                "runner_cmd and verify_cmd must be configured in bridle.toml [agent], not supplied via RPC"
                    .into(),
            ));
        }

        let idempotency_key = params
            .get("idempotency_key")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let caller_require_approval = params
            .get("require_approval")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let target = params.get("bridge");
        let (agent_cfg, project_ctx, store, plugins, active_runs, grant, session) = {
            let projects = self.projects.read().await;
            let proj = projects
                .get(&path)
                .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
            (
                proj.manifest.agent.clone(),
                proj.project_ctx.clone(),
                proj.store.clone(),
                proj.plugins.clone(),
                proj.active_runs.clone(),
                match target {
                    Some(t) => Some(bridge::Grant::capture(proj, t, &objective).await?),
                    None => None,
                },
                proj.session_id.clone(),
            )
        };

        let (selected, route) = provider::select(&plugins, &params, self.codex.as_deref()).await?;
        let external = selected.is_some();
        if external && (objective.trim().is_empty() || objective.len() > 2048 || objective.contains('@') ||
            grant.as_ref().is_none_or(|g| g.tools() != provider::TOOLS)) {
            return Err((-32602, "provider requires a short objective without @ references and exactly context.current, song.preview".into()));
        }
        if !external && agent_cfg.runner_cmd.is_empty() {
            return Err((
                -32000,
                "cannot start agent run: bridle.toml [agent].runner_cmd is not configured".into(),
            ));
        }
        if !external && agent_cfg.verify_cmd.is_empty() {
            return Err((
                -32000,
                "cannot start agent run: bridle.toml [agent].verify_cmd is required for host verification"
                    .into(),
            ));
        }

        // 1. Idempotency check: never launch a duplicate run for the same key.
        if let Some(ref key) = idempotency_key
            && let Some(existing) = store
                .find_run_by_idempotency(key)
                .await
                .map_err(|e| (-32000, e.to_string()))?
        {
            return Ok(json!({
                "run_id": existing.run_id,
                "status": existing.status,
                "base_revision": existing.base_revision,
                "deduplicated": true,
            }));
        }

        // 2. Fail-closed: verify active providers AND live bwrap/budget health probes via service dispatch.
        let services = plugins.list_services().await;
        for req_svc in [if external {"mcp.server"} else {"exec.sandbox"}, "policy.budget", selected.map_or("agent.runner",|p|p.service)] {
            if !services.iter().any(|s| s.service == req_svc) {
                return Err((
                    -32000,
                    format!("cannot start agent run: required service '{req_svc}' is not active"),
                ));
            }
        }
        if !external {
            let sb_health = plugins
                .call_service_command("exec.sandbox", "sandbox.health", json!({}))
                .await
                .map_err(|e| (-32000, format!("sandbox.health failed: {e}")))?;
            if sb_health.get("ok") != Some(&json!(true)) {
                return Err((-32000, format!("sandbox unhealthy (fail-closed): {sb_health}")));
            }
        }
        let bg_health = plugins
            .call_service_command("policy.budget", "budget.health", json!({}))
            .await
            .map_err(|e| (-32000, format!("budget.health failed: {e}")))?;
        if bg_health.get("ok") != Some(&json!(true)) {
            return Err((-32000, format!("budget policy unhealthy (fail-closed): {bg_health}")));
        }

        let run_id = format!(
            "run-{}",
            bridle_surface::generate_session_token()
                .map(|t| t[..16].to_string())
                .unwrap_or_else(|_| format!("{}", self.started_at.elapsed().as_nanos()))
        );
        let project_path_str = path.display().to_string();

        // 3. If policy (or caller) requires explicit approval before launch, hold in `blocked`.
        if external || agent_cfg.require_approval || caller_require_approval {
            store
                .create_agent_run(
                    &run_id,
                    idempotency_key.as_deref(),
                    &objective,
                    "",
                    "",
                    "blocked",
                )
                .await
                .map_err(|e| (-32000, e.to_string()))?;
            if let Err(error) = store.append_run_event(&run_id, "run.blocked", &json!({
                "reason": selected.map(|p|format!("{}: disclose objective, selection metadata and preview status?",p.destination))
                    .unwrap_or_else(||"explicit approval required before launching confined run".into()),
                "provider":selected.map(|p|p.id), "route":route,
                "target":target, "session":session
            })).await {
                let _ = store.transition_agent_run_status(&run_id, "blocked", "failed").await;
                return Err((-32000, error.to_string()));
            }
            project_ctx.emit(Event::new(
                "agent.run.blocked",
                "bridled",
                json!({
                    "project_path": project_path_str,
                    "run_id": run_id,
                    "status": "blocked",
                    "objective": objective,
                }),
            ));
            return Ok(json!({
                "run_id": run_id,
                "status": "blocked",
                "base_revision": "",
                "route":route,
                "deduplicated": false,
            }));
        }

        // 4. Persist queued -> launch confined run worker.
        store
            .create_agent_run(
                &run_id,
                idempotency_key.as_deref(),
                &objective,
                "",
                "",
                "queued",
            )
            .await
            .map_err(|e| (-32000, e.to_string()))?;

        let base_revision = self
            .launch_confined_run(
                &path,
                &run_id,
                &objective,
                grant,
                session,
                agent_cfg,
                project_ctx,
                store,
                plugins,
                active_runs,
            )
            .await?;

        Ok(json!({
            "run_id": run_id,
            "status": "running",
            "base_revision": base_revision,
            "deduplicated": false,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn launch_confined_run(
        &self,
        path: &Path,
        run_id: &str,
        objective: &str,
        grant: Option<bridge::Grant>,
        session: String,
        agent_cfg: bridle_plugin::AgentConfig,
        project_ctx: Context,
        store: Arc<ProjectStore>,
        plugins: Arc<PluginManager>,
        active_runs: Arc<RwLock<HashMap<String, ActiveRunHandle>>>,
    ) -> Result<String, (i64, String)> {
        let project_path_str = path.display().to_string();
        let prep = plugins
            .call_service_command(
                "exec.sandbox",
                "sandbox.prepare",
                json!({ "repo_path": project_path_str, "run_id": run_id }),
            )
            .await
            .map_err(|e| (-32000, format!("sandbox.prepare failed: {e}")))?;
        let workspace = prep
            .get("workspace")
            .and_then(Value::as_str)
            .ok_or_else(|| (-32000, "sandbox.prepare did not return 'workspace'".to_string()))?
            .to_string();
        let base_revision = prep
            .get("base_revision")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        store
            .update_agent_run(
                run_id,
                "running",
                "",
                &[],
                "",
                &json!([]),
                &json!("unknown"),
                None,
            )
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        let _ = store
            .append_run_event(
                run_id,
                "run.started",
                &json!({ "objective": objective, "base_revision": base_revision }),
            )
            .await;
        project_ctx.emit(Event::new(
            "agent.run.started",
            "bridled",
            json!({
                "project_path": project_path_str,
                "run_id": run_id,
                "status": "running",
                "base_revision": base_revision,
            }),
        ));

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let run_id_bg = run_id.to_string();
        let objective_bg = objective.to_string();
        let base_rev_bg = base_revision.clone();
        let active_runs_bg = active_runs.clone();

        let join = tokio::spawn(async move {
            let started = Instant::now();

            // Pre-flight budget check via `policy.budget` service.
            let budget = plugins
                .call_service_command(
                    "policy.budget",
                    "budget.check",
                    json!({
                        "run_id": run_id_bg,
                        "steps": 1,
                        "elapsed_secs": 0,
                        "output_bytes": 0,
                        "max_runtime_seconds": agent_cfg.max_runtime_seconds,
                        "max_output_bytes": agent_cfg.max_output_bytes,
                    }),
                )
                .await;
            if !matches!(&budget, Ok(b) if b["allowed"] == true) {
                let reason = budget.as_ref().ok().and_then(|b| b.get("reason"))
                    .and_then(Value::as_str)
                    .unwrap_or("budget check failed or invalid reply");
                let _ = store
                    .update_agent_run(
                        &run_id_bg,
                        "budget_exhausted",
                        "",
                        &[],
                        "",
                        &json!([]),
                        &json!("unknown"),
                        Some(reason),
                    )
                    .await;
                let _ = store
                    .append_run_event(&run_id_bg, "run.budget_exhausted", &json!({ "reason": reason }))
                    .await;
                let _ = plugins
                    .call_service_command("exec.sandbox", "sandbox.cleanup", json!({ "workspace": workspace }))
                    .await;
                active_runs_bg.write().await.remove(&run_id_bg);
                project_ctx.emit(Event::new(
                    "agent.run.updated",
                    "bridled",
                    json!({ "project_path": project_path_str, "run_id": run_id_bg, "status": "budget_exhausted" }),
                ));
                return;
            }

            let _ = store
                .append_run_event(&run_id_bg, "run.step", &json!({ "step": "runner.executing" }))
                .await;
            project_ctx.emit(Event::new(
                "agent.run.step",
                "bridled",
                json!({ "project_path": project_path_str, "run_id": run_id_bg, "step": "runner.executing" }),
            ));

            let mut cancellation = cancel_rx.clone();
            let run_fut = async {
                #[derive(serde::Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Plan { argv: Vec<String>, resume: bool }
                let invalid = || bridle_plugin::PluginError::Protocol {
                    plugin_id: "agent.runner".into(), message: "invalid or cancelled runner plan".into(),
                };
                let planning = plugins.call_service_command("agent.runner", "runner.plan", json!({
                    "run_id":run_id_bg,"objective":objective_bg,"runner_cmd":agent_cfg.runner_cmd,
                    "tools": grant.as_ref().map_or(&[][..], |g| g.tools()),
                    "timeout_secs":agent_cfg.max_runtime_seconds,"max_output_bytes":agent_cfg.max_output_bytes
                }));
                let result = tokio::select! {
                    _ = cancellation.changed() => return Err(invalid()),
                    _ = tokio::time::sleep(std::time::Duration::from_secs(agent_cfg.max_runtime_seconds.min(10))) => return Err(bridle_plugin::PluginError::Protocol { plugin_id: "agent.runner".into(), message: "planning timed out".into() }),
                    result = planning => result?,
                };
                let plan: Plan = serde_json::from_value(result).map_err(|_| invalid())?;
                if plan.argv.first().is_none_or(String::is_empty) || plan.argv.iter().any(|a| a.contains('\0')) || *cancellation.borrow() {
                    return Err(invalid());
                }
                store.append_run_event(&run_id_bg, "run.planned", &json!({
                    "resume": plan.resume, "substituted": plan.argv != agent_cfg.runner_cmd,
                    "argv_sha256": bridle_plugin::manifest::argv_digest(&plan.argv),
                })).await.map_err(|_| bridle_plugin::PluginError::Protocol {
                    plugin_id: "agent.runner".into(), message: "cannot audit runner plan".into(),
                })?;
                let script = learning::policy::script(&plan.argv[0], &plan.argv[1..]);
                let attempt = learning::Attempt::begin(&store, &session, "runner").await;
                if *cancellation.borrow() {
                    return Err(invalid());
                }
                // Only the host can launch a plan, always inside bwrap.
                let exec = json!({
                    "workspace": workspace,
                    "cmd": plan.argv,
                    "run_id": run_id_bg,
                    "objective": objective_bg,
                    "timeout_secs": agent_cfg.max_runtime_seconds,
                    "max_output_bytes": agent_cfg.max_output_bytes,
                });
                let result = if let Some(grant) = &grant {
                    grant.execute(&plugins, &store, exec, cancellation.clone(), started).await
                } else {
                    plugins.call_service_command("exec.sandbox", "sandbox.exec", exec).await
                };
                let ok = result.as_ref().is_ok_and(|v| v["exit_code"] == 0 && v["timed_out"] != true && v["cancelled"] != true);
                let action = if script.is_some() { "temporary.script" } else { "runner.execute" };
                attempt.finish("delegate", action, script, ok, "pending").await;
                result
            };
            tokio::pin!(run_fut);

            let mut was_cancelled = *cancel_rx.borrow();
            let runner_res = if was_cancelled {
                let _ = plugins
                    .call_service_command("exec.sandbox", "sandbox.cancel", json!({ "run_id": run_id_bg }))
                    .await;
                Err(bridle_plugin::PluginError::Protocol {
                    plugin_id: "exec.sandbox".into(),
                    message: "cancelled before start".into(),
                })
            } else {
                tokio::select! {
                    biased;
                    _ = cancel_rx.changed() => {
                        was_cancelled = true;
                        let _ = plugins
                            .call_service_command("exec.sandbox", "sandbox.cancel", json!({ "run_id": run_id_bg }))
                            .await;
                        run_fut.await
                    }
                    res = &mut run_fut => res,
                }
            };

            was_cancelled |= *cancel_rx.borrow();
            let (final_status, summary, changed_files, diff_text, verification, usage, error_msg) =
                if was_cancelled {
                    (
                        "cancelled".to_string(),
                        String::new(),
                        Vec::new(),
                        String::new(),
                        json!([]),
                        json!("unknown"),
                        Some("cancelled by caller".to_string()),
                    )
                } else {
                    match runner_res {
                        Err(e) => (
                            "failed".to_string(),
                            String::new(),
                            Vec::new(),
                            String::new(),
                            json!([]),
                            json!("unknown"),
                            Some(e.to_string()),
                        ),
                        Ok(val) => {
                            let stdout = val
                                .get("stdout")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .trim()
                                .to_string();
                            let stderr = val
                                .get("stderr")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .trim()
                                .to_string();
                            let exit_code = val
                                .get("exit_code")
                                .and_then(Value::as_i64)
                                .unwrap_or(-1);
                            let timed_out = val
                                .get("timed_out")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let cancelled_flag = val
                                .get("cancelled")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);

                            // Emit incremental runner output event.
                            let _ = store
                                .append_run_event(
                                    &run_id_bg,
                                    "run.output",
                                    &json!({ "stdout": stdout, "stderr": stderr, "exit_code": exit_code }),
                                )
                                .await;
                            project_ctx.emit(Event::new(
                                "agent.run.output",
                                "bridled",
                                json!({
                                    "project_path": project_path_str,
                                    "run_id": run_id_bg,
                                    "stdout": stdout,
                                    "stderr": stderr,
                                    "exit_code": exit_code,
                                }),
                            ));

                            // Independent host diff inspection (fail closed if diff errors!).
                            match plugins
                                .call_service_command(
                                    "exec.sandbox",
                                    "sandbox.diff",
                                    json!({ "workspace": workspace }),
                                )
                                .await
                            {
                                Err(err) => (
                                    "failed".to_string(),
                                    stdout,
                                    Vec::new(),
                                    String::new(),
                                    json!([]),
                                    json!("unknown"),
                                    Some(format!("sandbox.diff failed: {err}")),
                                ),
                                Ok(diff_res) => {
                                    let changed_files: Vec<String> = diff_res
                                        .get("changed_files")
                                        .and_then(Value::as_array)
                                        .map(|a| {
                                            a.iter()
                                                .filter_map(Value::as_str)
                                                .map(ToOwned::to_owned)
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    let diff_text = diff_res
                                        .get("diff")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .to_string();

                                    // Check protected_paths (e.g. test files) were not tampered with.
                                    let tampered: Vec<String> = changed_files
                                        .iter()
                                        .filter(|f| agent_cfg.protected_paths.contains(f))
                                        .cloned()
                                        .collect();

                                    // Mandatory independent host verification inside bwrap.
                                    let _ = store
                                        .append_run_event(
                                            &run_id_bg,
                                            "run.step",
                                            &json!({ "step": "verification.running" }),
                                        )
                                        .await;
                                    let mut ver_records = Vec::new();
                                    let mut ver_passed = tampered.is_empty();
                                    if ver_passed {
                                        match plugins
                                            .call_service_command(
                                                "exec.sandbox",
                                                "sandbox.exec",
                                                json!({
                                                    "workspace": workspace,
                                                    "cmd": agent_cfg.verify_cmd,
                                                    "timeout_secs": agent_cfg.max_runtime_seconds.min(300),
                                                    "max_output_bytes": agent_cfg.max_output_bytes,
                                                }),
                                            )
                                            .await
                                        {
                                            Ok(vres) => {
                                                let v_exit = vres
                                                    .get("exit_code")
                                                    .and_then(Value::as_i64)
                                                    .unwrap_or(-1);
                                                if v_exit != 0 {
                                                    ver_passed = false;
                                                }
                                                ver_records.push(json!({
                                                    "cmd": agent_cfg.verify_cmd,
                                                    "exit_code": v_exit,
                                                    "stdout": vres.get("stdout").cloned().unwrap_or(Value::Null),
                                                    "stderr": vres.get("stderr").cloned().unwrap_or(Value::Null),
                                                    "timed_out": vres.get("timed_out").cloned().unwrap_or(json!(false)),
                                                }));
                                            }
                                            Err(err) => {
                                                ver_passed = false;
                                                ver_records.push(json!({
                                                    "cmd": agent_cfg.verify_cmd,
                                                    "error": err.to_string(),
                                                }));
                                            }
                                        }
                                    }

                                    let (status, err) = if cancelled_flag {
                                        ("cancelled", Some("cancelled".to_string()))
                                    } else if timed_out {
                                        ("budget_exhausted", Some("runner timed out".to_string()))
                                    } else if !tampered.is_empty() {
                                        (
                                            "failed",
                                            Some(format!(
                                                "runner modified protected path(s): {}",
                                                tampered.join(", ")
                                            )),
                                        )
                                    } else if !ver_passed {
                                        (
                                            "failed",
                                            Some("independent verification check failed".to_string()),
                                        )
                                    } else if exit_code != 0 {
                                        (
                                            "failed",
                                            Some(format!("runner exited with code {exit_code}")),
                                        )
                                    } else {
                                        ("completed", None)
                                    };

                                    (
                                        status.to_string(),
                                        stdout,
                                        changed_files,
                                        diff_text,
                                        Value::Array(ver_records),
                                        json!("unknown"),
                                        err,
                                    )
                                }
                            }
                        }
                    }
                };

            let _ = store
                .update_agent_run(
                    &run_id_bg,
                    &final_status,
                    &summary,
                    &changed_files,
                    &diff_text,
                    &verification,
                    &usage,
                    error_msg.as_deref(),
                )
                .await;
            let _ = store
                .append_run_event(
                    &run_id_bg,
                    "run.finished",
                    &json!({
                        "status": final_status,
                        "base_revision": base_rev_bg,
                        "changed_files": changed_files,
                        "elapsed_ms": started.elapsed().as_millis() as u64,
                        "error": error_msg,
                    }),
                )
                .await;
            let _ = plugins
                .call_service_command("exec.sandbox", "sandbox.cleanup", json!({ "workspace": workspace }))
                .await;
            active_runs_bg.write().await.remove(&run_id_bg);

            project_ctx.emit(Event::new(
                "agent.run.updated",
                "bridled",
                json!({
                    "project_path": project_path_str,
                    "run_id": run_id_bg,
                    "status": final_status,
                }),
            ));
        });

        active_runs
            .write()
            .await
            .insert(run_id.to_string(), ActiveRunHandle { cancel_tx, join });

        Ok(base_revision)
    }

    async fn handle_agent_approve(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let run_id = require_str(&params, "run_id")?;
        let (agent_cfg, project_ctx, store, plugins, active_runs, session) = {
            let projects = self.projects.read().await;
            let proj = projects
                .get(&path)
                .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
            (
                proj.manifest.agent.clone(),
                proj.project_ctx.clone(),
                proj.store.clone(),
                proj.plugins.clone(),
                proj.active_runs.clone(),
                proj.session_id.clone(),
            )
        };
        let run = store
            .get_agent_run(run_id)
            .await
            .map_err(|e| (-32000, e.to_string()))?
            .ok_or_else(|| (-32004, format!("run not found: {run_id}")))?;

        if run.status != "blocked" || run.error.is_some() {
            return Err((-32000,"run is not awaiting approval".into()));
        }
        // Never recreate a grant from the current selection. Legacy approval
        // records without a target authorize only a normal confined command.
        let history = store.list_run_events(run_id, 0, 100).await
            .map_err(|e| (-32000, e.to_string()))?;
        let event = history.iter().find(|e| e.kind == "run.blocked")
            .ok_or_else(|| (-32000, "missing approval request".to_string()))?;
        let grant = if event.payload["target"].is_null() {
            None
        } else {
            let projects = self.projects.read().await;
            let captured = match projects.get(&path) {
                Some(p) if p.session_id == event.payload["session"] && Arc::ptr_eq(&plugins, &p.plugins) => {
                    bridge::Grant::capture(p, &event.payload["target"], &run.objective).await
                }
                _ => Err((-32000, "expired session".to_string())),
            };
            drop(projects);
            match captured {
                Ok(grant) => Some(grant),
                Err(err) => {
                    if store.transition_agent_run_status(run_id, "blocked", "cancelled").await
                        .map_err(|e| (-32000, e.to_string()))? {
                        let _ = store.append_run_event(run_id, "run.finished",
                            &json!({"status":"cancelled", "error":err.1})).await;
                        project_ctx.emit(Event::new("agent.run.updated", "bridled", json!({
                            "project_path":path, "run_id":run_id, "status":"cancelled"
                        })));
                    }
                    return Err(err);
                }
            }
        };
        let selected = provider::check(&plugins, event.payload.get("provider").filter(|v| !v.is_null())).await?;
        if let Some(provider) = selected {
            if provider.id == "agent-codex" && event.payload["route"]["adapter_sha256"].as_str()
                != self.codex.as_ref().map(|core| core.digest.as_str()) {
                return Err((-32000, "Codex adapter changed; start a new request".into()));
            }
            let selection = grant.as_ref().ok_or_else(|| (-32000,"missing grant".to_string()))?.selection();
            if history.iter().any(|e| e.kind == "run.approved") || params["consent"] != json!({
                "destination":provider.destination, "data":["objective","selection metadata","preview status"],
                "objective":run.objective,"selection":selection
            }) {
                return Err((-32000,"new run and explicit provider disclosure consent required".into()));
            }
        } else if params.get("consent").is_some() {
            return Err((-32602,"not a provider disclosure request".into()));
        }
        // Atomic CAS `blocked -> queued` so concurrent double-clicks or
        // approve-vs-deny races can never launch two runs.
        let claimed = store
            .transition_agent_run_status(run_id, "blocked", "queued")
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        if !claimed {
            return Err((
                -32000,
                format!("run '{run_id}' is no longer 'blocked' (current: '{}')", run.status),
            ));
        }

        if let Some(provider) = selected {
            let result = provider::launch(provider, self.codex.clone(), run_id, run.objective, grant.unwrap(), agent_cfg, project_ctx,
                store.clone(), plugins, active_runs, path).await;
            if result.is_err() {
                let _ = store.transition_agent_run_status(run_id, "queued", "failed").await;
            }
            return result;
        }
        let _ = store
            .append_run_event(run_id, "run.approved", &json!({ "actor": "user" }))
            .await;
        let base_revision = match self
            .launch_confined_run(
                &path,
                run_id,
                &run.objective,
                grant,
                session,
                agent_cfg,
                project_ctx,
                store.clone(),
                plugins,
                active_runs,
            )
            .await
        {
            Ok(rev) => rev,
            Err(err) => {
                let _ = store
                    .update_agent_run(
                        run_id,
                        "failed",
                        "",
                        &[],
                        "",
                        &json!([]),
                        &json!("unknown"),
                        Some(&err.1),
                    )
                    .await;
                return Err(err);
            }
        };
        Ok(json!({
            "run_id": run_id,
            "status": "running",
            "base_revision": base_revision,
        }))
    }

    async fn handle_agent_deny(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let run_id = require_str(&params, "run_id")?;
        let reason = params
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("denied by user");
        let (project_ctx, store) = {
            let projects = self.projects.read().await;
            let proj = projects
                .get(&path)
                .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
            (proj.project_ctx.clone(), proj.store.clone())
        };
        let claimed = store
            .transition_agent_run_status(run_id, "blocked", "cancelled")
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        if !claimed {
            return Err((
                -32000,
                format!("run '{run_id}' is not 'blocked' or not found"),
            ));
        }
        store
            .update_agent_run(
                run_id,
                "cancelled",
                "",
                &[],
                "",
                &json!([]),
                &json!("unknown"),
                Some(reason),
            )
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        let _ = store
            .append_run_event(run_id, "run.denied", &json!({ "reason": reason }))
            .await;
        project_ctx.emit(Event::new(
            "agent.run.updated",
            "bridled",
            json!({
                "project_path": path.display().to_string(),
                "run_id": run_id,
                "status": "cancelled",
            }),
        ));
        Ok(json!({ "run_id": run_id, "status": "cancelled", "reason": reason }))
    }

    async fn handle_agent_list(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let limit = params
            .get("limit")
            .and_then(Value::as_i64)
            .unwrap_or(50)
            .clamp(1, 200);
        let store = {
            let projects = self.projects.read().await;
            let proj = projects
                .get(&path)
                .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
            proj.store.clone()
        };
        let runs = store
            .list_agent_runs(limit)
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        Ok(json!({ "runs": runs }))
    }

    async fn handle_agent_status(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let run_id = require_str(&params, "run_id")?;
        let store = {
            let projects = self.projects.read().await;
            let proj = projects
                .get(&path)
                .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
            proj.store.clone()
        };
        let run = store
            .get_agent_run(run_id)
            .await
            .map_err(|e| (-32000, e.to_string()))?
            .ok_or_else(|| (-32004, format!("run not found: {run_id}")))?;
        Ok(json!({
            "run_id": run.run_id,
            "status": run.status,
            "objective": run.objective,
            "base_revision": run.base_revision,
            "summary": run.summary,
            "error": run.error,
            "updated_at": run.updated_at,
        }))
    }

    async fn handle_agent_result(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let run_id = require_str(&params, "run_id")?;
        let store = {
            let projects = self.projects.read().await;
            let proj = projects
                .get(&path)
                .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
            proj.store.clone()
        };
        let run = store
            .get_agent_run(run_id)
            .await
            .map_err(|e| (-32000, e.to_string()))?
            .ok_or_else(|| (-32004, format!("run not found: {run_id}")))?;
        Ok(serde_json::to_value(run).unwrap_or(Value::Null))
    }

    async fn handle_agent_events(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let run_id = require_str(&params, "run_id")?;
        let after_seq = params.get("after_seq").and_then(Value::as_i64).unwrap_or(0);
        let limit = params
            .get("limit")
            .and_then(Value::as_i64)
            .unwrap_or(100)
            .min(500);
        let store = {
            let projects = self.projects.read().await;
            let proj = projects
                .get(&path)
                .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
            proj.store.clone()
        };
        let events = store
            .list_run_events(run_id, after_seq, limit)
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        Ok(json!({ "run_id": run_id, "events": events }))
    }

    async fn handle_agent_cancel(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let run_id = require_str(&params, "run_id")?;
        let (active_runs, plugins) = {
            let projects = self.projects.read().await;
            let proj = projects
                .get(&path)
                .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
            (proj.active_runs.clone(), proj.plugins.clone())
        };
        let signalled = if let Some(h) = active_runs.read().await.get(run_id) {
            let _ = h.cancel_tx.send(true);
            true
        } else {
            false
        };
        let _ = plugins
            .call_service_command("exec.sandbox", "sandbox.cancel", json!({ "run_id": run_id }))
            .await;
        Ok(json!({ "run_id": run_id, "cancelling": signalled }))
    }

    async fn handle_plugin_assets_dir(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let plugin_id = require_str(&params, "plugin_id")?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let dir = proj
            .plugins
            .assets_dir_for(plugin_id)
            .await
            .map(|p| p.display().to_string());
        Ok(json!({ "plugin_id": plugin_id, "assets_dir": dir }))
    }

    async fn handle_events_list(&self, params: Value) -> Result<Value, (i64, String)> {
        let after_seq = params
            .get("after_seq")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let topic_prefix = params
            .get("topic_prefix")
            .and_then(Value::as_str)
            .unwrap_or("");
        let project_filter = params
            .get("project_path")
            .or_else(|| params.get("path"))
            .and_then(Value::as_str);
        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(100)
            .min(500) as usize;
        let (events, latest_seq) = self
            .event_log
            .list(after_seq, topic_prefix, project_filter, limit)
            .await;
        Ok(json!({
            "events": events,
            "latest_seq": latest_seq,
        }))
    }

    async fn handle_events_emit(&self, params: Value) -> Result<Value, (i64, String)> {
        let topic = require_str(&params, "topic")?;
        if topic.contains('\n') || topic.contains('\r') {
            return Err((-32602, "event topic must not contain newlines".into()));
        }
        // Reserve kernel-owned topic prefixes so external callers cannot forge kernel events.
        for reserved in ["plugin.", "command.", "daemon.", "agent.", "control."] {
            if topic.starts_with(reserved) {
                return Err((
                    -32602,
                    format!("topic '{topic}' uses reserved kernel prefix '{reserved}'"),
                ));
            }
        }
        let mut payload = params.get("payload").cloned().unwrap_or_else(|| json!({}));
        if let Some(raw) = payload["project_path"].as_str() {
            let path = std::fs::canonicalize(raw).map_err(|e| (-32602, e.to_string()))?;
            payload["project_path"] = json!(path);
        }
        let ev = Event::new(topic, "rpc", payload);
        self.root_ctx.emit(ev);
        Ok(json!({ "emitted": true }))
    }

    async fn handle_command_list(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let commands = proj.plugins.list_commands().await;
        Ok(json!({ "commands": commands }))
    }

    async fn handle_service_list(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let services = proj.plugins.list_services().await;
        Ok(json!({ "services": services }))
    }

    async fn handle_command_run(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let command = require_str(&params, "command")?;
        if command == "song.library" {
            return Err((-32000, "chart collection is editor-only".into()));
        }
        // Keep internal host/runner service commands off public `command.run`.
        for internal_prefix in ["sandbox.", "budget.", "runner.", "adaptation."] {
            if command.starts_with(internal_prefix) {
                return Err((
                    -32000,
                    format!("internal service command '{command}' cannot be invoked via command.run"),
                ));
            }
        }
        let args = params.get("args").cloned().unwrap_or_else(|| json!({}));

        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;

        let attempt = learning::Attempt::begin(&proj.store, &proj.session_id, "command").await;
        // Do not persist caller-supplied names unless in the active catalog.
        let commands = proj.plugins.list_commands().await;
        let action = commands.iter().find(|c| c.name == command && command.len() <= 128)
            .map_or("unlisted", |c| c.name.as_str());
        let variant = learning::policy::command_variant(&commands, action, &args);
        let result = proj.plugins.call_command(command, args).await;
        let outcome_label = if result.is_ok() { "ok" } else { "error" };
        attempt.finish("invoke", action, variant, result.is_ok(), "pending").await;

        proj.project_ctx.emit(Event::new(
            "command.completed",
            "bridled",
            json!({
                "project": proj.name,
                "project_path": path.display().to_string(),
                "command": command,
                "outcome": outcome_label,
            }),
        ));

        result.map_err(|e| (-32000, e.to_string()))
    }

    async fn handle_plugin_inspect(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let plugin_id = require_str(&params, "plugin_id")?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let info = proj
            .plugins
            .inspect(plugin_id)
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        Ok(serde_json::to_value(info).unwrap_or(Value::Null))
    }

    async fn handle_plugin_mutate(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let plugin_id = require_str(&params, "plugin_id")?;
        let files: BTreeMap<String, String> = serde_json::from_value(
            params
                .get("files")
                .cloned()
                .ok_or_else(|| (-32602, "missing 'files' map".to_string()))?,
        )
        .map_err(|e| (-32602, format!("invalid 'files' map: {e}")))?;

        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let outcome = proj
            .plugins
            .mutate(plugin_id, files)
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        sync_lockfile_entry(&path, plugin_id);
        Ok(serde_json::to_value(outcome).unwrap_or(Value::Null))
    }

    async fn handle_trace_predict(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let input = require_str(&params, "input")?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let pred = self
            .needle
            .predict_shadow(&proj.store, input)
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        Ok(json!({ "prediction": pred }))
    }

    async fn handle_trace_feedback(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let trace_id = params
            .get("trace_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| (-32602, "missing integer 'trace_id'".to_string()))?;
        let feedback = learning::feedback(&params)?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let _guard = proj.learning_admin.lock().await;
        proj.store
            .set_trace_feedback(trace_id, feedback)
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        Ok(json!({ "trace_id": trace_id, "feedback": feedback }))
    }

    async fn handle_trace_export(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let limit = params.get("limit").and_then(Value::as_i64).unwrap_or(500);
        let out_path = params
            .get("output")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .unwrap_or_else(|| path.join(".bridle/needle-train.jsonl"));

        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let count = NeedlePredictor::export_finetune_jsonl(&proj.store, &out_path, limit)
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        let commands = NeedlePredictor::finetune_commands(
            &out_path,
            &path.join(".bridle/adapter.safetensors"),
            &path.join(".bridle/needle-tuned.cact"),
        );
        Ok(json!({
            "exported_traces": count,
            "jsonl_path": out_path.display().to_string(),
            "next_commands": commands,
        }))
    }

    async fn handle_rhythm_summary(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let habits = proj
            .store
            .command_habits(10)
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        let adapters = proj
            .store
            .list_adapters()
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        Ok(json!({
            "project": proj.name,
            "top_commands": habits,
            "adapters": adapters,
        }))
    }

    async fn handle_adapter_list(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let adapters = proj
            .store
            .list_adapters()
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        Ok(json!({ "adapters": adapters }))
    }

    async fn handle_adapter_activate(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let adapter_id = params
            .get("adapter_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| (-32602, "missing integer 'adapter_id'".to_string()))?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        proj.store
            .activate_adapter(adapter_id)
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        Ok(json!({ "activated": adapter_id }))
    }

    async fn handle_memory_compact(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let limit = params.get("limit").and_then(Value::as_i64).unwrap_or(20);
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;

        let _guard = proj.learning_admin.lock().await;
        if proj.store.learning_epoch().await.map_err(|e| (-32000, e.to_string()))?.is_none() {
            return Err((-32000, "learning disabled".into()));
        }
        let summary = compact_recent_turns(&proj.store, &self.embedder, limit)
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        Ok(json!({ "compacted": summary }))
    }

    async fn handle_memory_search(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let query = require_str(&params, "query")?;
        let mode = params.get("mode").and_then(Value::as_str).unwrap_or("vector");
        let limit = params.get("limit").and_then(Value::as_i64).unwrap_or(5);

        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;

        let hits = if mode == "fts" {
            proj.store
                .search_synopses_fts(query, limit)
                .await
                .map_err(|e| (-32000, e.to_string()))?
        } else {
            let q_vec = self.embedder.embed(query).await;
            proj.store
                .search_synopses_vector(&q_vec, limit)
                .await
                .map_err(|e| (-32000, e.to_string()))?
        };
        Ok(json!({ "mode": mode, "hits": hits }))
    }

    async fn handle_intel_route(&self, params: Value) -> Result<Value, (i64, String)> {
        let input = require_str(&params, "input")?;
        let decision = self
            .router
            .route(input)
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        Ok(serde_json::to_value(decision).unwrap_or(Value::Null))
    }

    async fn handle_process_start(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let name = require_str(&params, "name")?;
        let program = require_str(&params, "program")?;
        let args: Vec<String> = params
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default();

        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;

        let script = learning::policy::script(program, &args);
        let attempt = if script.is_some() {
            Some(learning::Attempt::begin(&proj.store, &proj.session_id, "process").await)
        } else { None };
        let started = proj.supervisor.start(name, program, &args, &path).await;
        if let Some(attempt) = attempt {
            // This observes spawn, not eventual exit or user acceptance.
            attempt.finish("spawn", "temporary.script", script, started.is_ok(), "pending").await;
        }
        let info = started.map_err(|e| (-32000, e.to_string()))?;
        Ok(serde_json::to_value(info).unwrap_or(Value::Null))
    }

    async fn handle_process_stop(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let name = require_str(&params, "name")?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let stopped = proj
            .supervisor
            .stop(name)
            .await
            .map_err(|e| (-32000, e.to_string()))?;
        Ok(json!({ "name": name, "stopped": stopped }))
    }

    async fn handle_process_list(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
        let list = proj.supervisor.list().await;
        Ok(json!({ "processes": list }))
    }
}

fn canonical_project_path(params: &Value) -> Result<PathBuf, (i64, String)> {
    let raw = require_str(params, "path")?;
    let p = PathBuf::from(raw);
    Ok(std::fs::canonicalize(&p).unwrap_or(p))
}

/// Stable topological sort placing service providers before their `inject` consumers.
fn topo_sort_plugins<'a>(
    items: Vec<(
        &'a bridle_plugin::ProjectPluginRef,
        PathBuf,
        Option<PluginManifest>,
        Option<String>,
    )>,
) -> Vec<(
    &'a bridle_plugin::ProjectPluginRef,
    PathBuf,
    Option<PluginManifest>,
    Option<String>,
)> {
    let n = items.len();
    let mut provider_of: HashMap<String, usize> = HashMap::new();
    for (idx, (_, _, pm, _)) in items.iter().enumerate() {
        if let Some(m) = pm {
            for svc in &m.runtime.provide {
                provider_of.entry(svc.clone()).or_insert(idx);
            }
        }
    }

    let mut indegree = vec![0usize; n];
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (idx, (_, _, pm, _)) in items.iter().enumerate() {
        if let Some(m) = pm {
            for dep in &m.runtime.inject {
                if let Some(&prov_idx) = provider_of.get(dep)
                    && prov_idx != idx
                {
                    adj[prov_idx].push(idx);
                    indegree[idx] += 1;
                }
            }
        }
    }

    let mut ready: VecDeque<usize> = (0..n).filter(|&i| indegree[i] == 0).collect();
    let mut order = Vec::with_capacity(n);
    while let Some(u) = ready.pop_front() {
        order.push(u);
        for &v in &adj[u] {
            indegree[v] -= 1;
            if indegree[v] == 0 {
                ready.push_back(v);
            }
        }
    }
    // Append any remaining cycle participants in original order.
    if order.len() < n {
        for i in 0..n {
            if !order.contains(&i) {
                order.push(i);
            }
        }
    }

    let mut slots: Vec<Option<_>> = items.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|i| slots[i].take())
        .collect()
}

fn require_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, (i64, String)> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| (-32602, format!("missing string parameter '{key}'")))
}

fn outcome_to_json(outcome: ReloadOutcome) -> Value {
    match outcome {
        ReloadOutcome::Active {
            plugin_id,
            version,
            snapshot_id,
        } => json!({
            "plugin_id": plugin_id,
            "status": "active",
            "version": version,
            "snapshot_id": snapshot_id,
        }),
        ReloadOutcome::PendingApproval { plugin_id, pending } => json!({
            "plugin_id": plugin_id,
            "status": "pending_approval",
            "pending": pending,
        }),
    }
}

/// Keep `bridle.lock` in sync when a user explicitly mutates or rolls back a plugin.
fn sync_lockfile_entry(project_path: &Path, plugin_id: &str) {
    let lock_path = project_path.join(bridle_plugin::LOCKFILE_NAME);
    if !lock_path.is_file() {
        return;
    }
    let plugin_dir = project_path
        .join(bridle_plugin::PLUGINS_DIR_NAME)
        .join(plugin_id);
    if let (Ok(mut lf), Ok((pm, _)), Ok((_, hash))) = (
        Lockfile::load(&lock_path),
        PluginManifest::load_from_dir(&plugin_dir),
        bundle_plugin_dir(&plugin_dir),
    ) && let Some(existing) = lf.get(plugin_id).cloned()
    {
        lf.upsert(bridle_plugin::LockedPlugin {
            id: plugin_id.to_string(),
            source: existing.source,
            version: pm.plugin.version,
            sha256: hash,
        });
        let _ = lf.save(&lock_path);
    }
}

/// Bind a Unix domain socket and serve JSON-RPC 2.0 requests until shutdown.
pub async fn serve(daemon: Arc<Daemon>, socket_path: impl AsRef<Path>) -> std::io::Result<()> {
    let sock = socket_path.as_ref();
    *daemon.socket_path.write().await = Some(sock.to_path_buf());
    if let Some(parent) = sock.parent() {
        std::fs::create_dir_all(parent)?;
    }
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    let mut lock_name = sock.as_os_str().to_owned();
    lock_name.push(".daemon.lock");
    let lock = std::fs::File::options().write(true).create(true).truncate(false).open(lock_name)?;
    lock.try_lock().map_err(std::io::Error::from)?;
    if let Ok(meta) = sock.symlink_metadata() {
        if !meta.file_type().is_socket() || !matches!(UnixStream::connect(sock).await, Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused) {
            return Err(std::io::ErrorKind::AddrInUse.into());
        }
        std::fs::remove_file(sock)?;
    }

    let listener = UnixListener::bind(sock)?;
    let bound = sock.symlink_metadata()?;
    std::fs::set_permissions(sock, std::fs::Permissions::from_mode(0o600))?;
    info!(socket = %sock.display(), "bridled listening");

    let mut shutdown_rx = daemon.subscribe_shutdown();

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    info!("bridled received shutdown signal");
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let d = daemon.clone();
                        tokio::spawn(async move {
                            handle_connection(d, stream).await;
                        });
                    }
                    Err(err) => {
                        warn!(error = %err, "accept failed");
                    }
                }
            }
        }
    }

    daemon.shutdown_all().await;
    if sock.symlink_metadata().is_ok_and(|m| m.dev() == bound.dev() && m.ino() == bound.ino()) {
        let _ = std::fs::remove_file(sock);
    }
    Ok(())
}

async fn handle_connection(daemon: Arc<Daemon>, stream: UnixStream) {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader);
    let mut buf = String::new();

    loop {
        buf.clear();
        match lines.read_line(&mut buf).await {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = buf.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let resp = match serde_json::from_str::<RpcRequest>(trimmed) {
                    Ok(req) => daemon.handle_request(req).await,
                    Err(e) => RpcResponse::err(0, -32700, format!("parse error: {e}")),
                };
                if let Ok(mut out) = serde_json::to_string(&resp) {
                    out.push('\n');
                    if writer.write_all(out.as_bytes()).await.is_err() {
                        break;
                    }
                    let _ = writer.flush().await;
                }
            }
            Err(err) => {
                error!(error = %err, "connection read error");
                break;
            }
        }
    }
}
