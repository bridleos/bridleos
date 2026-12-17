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
use bridle_plugin::{PluginManager, ProcessSupervisor, ProjectManifest, ReloadOutcome, plugin_contract};
use bridle_rpc::{RpcRequest, RpcResponse};
use bridle_store::{GlobalStore, ProjectStore};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{RwLock, watch};
use tracing::{error, info, warn};

const MAX_BUFFERED_EVENTS: usize = 1000;

#[derive(Debug, Clone, serde::Serialize)]
struct SequencedEvent {
    seq: u64,
    topic: String,
    source: String,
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
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let item = SequencedEvent {
            seq,
            topic: ev.topic,
            source: ev.source,
            payload: ev.payload,
        };
        let mut guard = self.events.write().await;
        if guard.len() >= MAX_BUFFERED_EVENTS {
            guard.pop_front();
        }
        guard.push_back(item.clone());
        item
    }

    async fn list(&self, after_seq: u64, topic_prefix: &str, limit: usize) -> (Vec<SequencedEvent>, u64) {
        let guard = self.events.read().await;
        let latest_seq = guard.back().map_or(0, |e| e.seq);
        let items = guard
            .iter()
            .filter(|e| e.seq > after_seq && e.topic.starts_with(topic_prefix))
            .take(limit)
            .cloned()
            .collect();
        (items, latest_seq)
    }
}

struct MountedProject {
    name: String,
    project_ctx: Context,
    store: Arc<ProjectStore>,
    plugins: PluginManager,
    supervisor: ProcessSupervisor,
}

/// Core state owned by `bridled`.
pub struct Daemon {
    root_ctx: Context,
    global_store: GlobalStore,
    embedder: LocalHashEmbedder,
    router: ModelRouter,
    needle: NeedlePredictor,
    started_at: Instant,
    projects: RwLock<HashMap<PathBuf, MountedProject>>,
    event_log: Arc<EventLog>,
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
        let global_store = GlobalStore::open(global_db_path)
            .await
            .map_err(|e| e.to_string())?;
        let (shutdown_tx, _) = watch::channel(false);
        let root_ctx = Context::root();
        let event_log = EventLog::new();
        Self::spawn_event_collector(&root_ctx, event_log.clone());
        Ok(Arc::new(Self {
            root_ctx,
            global_store,
            embedder: LocalHashEmbedder,
            router: ModelRouter::new(Arc::new(HybridClassifier::from_env())),
            needle: NeedlePredictor::default(),
            started_at: Instant::now(),
            projects: RwLock::new(HashMap::new()),
            event_log,
            shutdown_tx,
        }))
    }

    pub async fn new_in_memory() -> Result<Arc<Self>, String> {
        let global_store = GlobalStore::open_in_memory()
            .await
            .map_err(|e| e.to_string())?;
        let (shutdown_tx, _) = watch::channel(false);
        let root_ctx = Context::root();
        let event_log = EventLog::new();
        Self::spawn_event_collector(&root_ctx, event_log.clone());
        Ok(Arc::new(Self {
            root_ctx,
            global_store,
            embedder: LocalHashEmbedder,
            router: ModelRouter::new(Arc::new(HybridClassifier::offline_only())),
            needle: NeedlePredictor::default(),
            started_at: Instant::now(),
            projects: RwLock::new(HashMap::new()),
            event_log,
            shutdown_tx,
        }))
    }

    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub async fn shutdown_all(&self) {
        let projects: Vec<MountedProject> = {
            let mut guard = self.projects.write().await;
            guard.drain().map(|(_, v)| v).collect()
        };
        for p in projects {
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
            "project.mount" => self.handle_mount(params).await,
            "project.unmount" => self.handle_unmount(params).await,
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
            "memory.compact" => self.handle_memory_compact(params).await,
            "memory.search" => self.handle_memory_search(params).await,
            "intel.route" => self.handle_intel_route(params).await,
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

    async fn handle_mount(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let (manifest, manifest_path) = ProjectManifest::load_from_dir(&path)
            .map_err(|e| (-32000, format!("failed to load project manifest: {e}")))?;
        let project_name = manifest.display_name().to_string();

        // Unmount previous instance if already mounted at this path.
        if let Some(prev) = self.projects.write().await.remove(&path) {
            prev.plugins.dispose_all().await;
            prev.project_ctx.dispose().await;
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
        let manager = PluginManager::new(project_ctx.clone(), store.clone());
        let supervisor = ProcessSupervisor::new(project_ctx.clone());

        let mut results = Vec::new();
        for pref in manifest.plugins.iter().filter(|p| p.enabled) {
            let materialized = path.join(bridle_plugin::PLUGINS_DIR_NAME).join(&pref.id);
            let plugin_dir = if materialized.join("plugin.toml").is_file() {
                materialized
            } else if pref.source.starts_with('/') {
                PathBuf::from(&pref.source)
            } else {
                path.join(&pref.source)
            };
            let role_override = (pref.role == PluginRole::Host).then_some(PluginRole::Host);
            match manager.mount_or_reload_with_role(&plugin_dir, role_override).await {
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
                name: project_name.clone(),
                project_ctx,
                store,
                plugins: manager,
                supervisor,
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

    async fn handle_unmount(&self, params: Value) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let removed = self.projects.write().await.remove(&path);
        match removed {
            Some(proj) => {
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
            .approve(plugin_id, &caps, "user")
            .await
            .map_err(|e| (-32000, e.to_string()))?;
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
        Ok(outcome_to_json(outcome))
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
        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(100)
            .min(500) as usize;
        let (events, latest_seq) = self.event_log.list(after_seq, topic_prefix, limit).await;
        Ok(json!({
            "events": events,
            "latest_seq": latest_seq,
        }))
    }

    async fn handle_events_emit(&self, params: Value) -> Result<Value, (i64, String)> {
        let topic = require_str(&params, "topic")?;
        let source = params
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("rpc");
        let payload = params.get("payload").cloned().unwrap_or_else(|| json!({}));
        let ev = Event::new(topic, source, payload);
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
        let args = params.get("args").cloned().unwrap_or_else(|| json!({}));

        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;

        let result = proj.plugins.call_command(command, args.clone()).await;
        let outcome_label = if result.is_ok() { "ok" } else { "error" };
        let input_str = format!("{command} {args}");
        let shadow = self
            .needle
            .predict_shadow(&proj.store, &input_str)
            .await
            .ok()
            .flatten();
        let predicted_cmd = shadow.as_ref().map(|p| p.command.as_str());
        let confidence = shadow.as_ref().map_or(0.0, |p| f64::from(p.confidence));
        let default_feedback = if result.is_ok() { "accepted" } else { "pending" };

        let _ = proj
            .store
            .record_turn(&input_str, None, Some(command), Some(outcome_label), None)
            .await;
        let _ = proj
            .store
            .record_trace(
                &input_str,
                predicted_cmd,
                command,
                &args,
                confidence,
                default_feedback,
            )
            .await;

        proj.project_ctx.emit(Event::new(
            "command.completed",
            "bridled",
            json!({
                "project": proj.name,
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
        let feedback = require_str(&params, "feedback")?;
        let projects = self.projects.read().await;
        let proj = projects
            .get(&path)
            .ok_or_else(|| (-32004, format!("project not mounted: {}", path.display())))?;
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

        let info = proj
            .supervisor
            .start(name, program, &args, &path)
            .await
            .map_err(|e| (-32000, e.to_string()))?;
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

/// Bind a Unix domain socket and serve JSON-RPC 2.0 requests until shutdown.
pub async fn serve(daemon: Arc<Daemon>, socket_path: impl AsRef<Path>) -> std::io::Result<()> {
    let sock = socket_path.as_ref();
    if let Some(parent) = sock.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if sock.exists() {
        let _ = std::fs::remove_file(sock);
    }

    let listener = UnixListener::bind(sock)?;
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
    let _ = std::fs::remove_file(sock);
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
