//! Editor-only recovery snapshots never enter context, command history, traces or events.
use super::{Daemon, PluginManager, canonical_project_path, control, learning, require_str};
use serde_json::{Value, json};

use super::bridge::Lease;
use tokio::sync::oneshot;

pub(super) const PREVIEW: &str = "song.preview";

pub(super) const METHODS: &[&str] = &[
    "songbook.open",
    "control.current",
    "context.publish",
    PREVIEW,
    "preview.pending",
    "preview.applied",
];

struct Preview {
    ticket: String,
    options: Value,
    lease: Lease,
    rendered: bool,
    ack: oneshot::Sender<()>,
}

impl Preview {
    fn live(&self) -> bool {
        self.lease.live() && !self.ack.is_closed()
    }
}

#[derive(Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Recovery {
    selection: String,
    drafts: std::collections::BTreeMap<String, String>,
}

#[derive(Default)]
pub(super) struct Editor {
    recovery: Recovery,
    recovery_unavailable: bool,
    pub(super) controls: control::Controls,
    revision: u64,
    selections: Vec<String>,
    pub(super) current: Value,
    pending: Option<Preview>,
}

impl Editor {
    pub(super) fn request_preview(
        &mut self,
        options: Value,
        lease: Lease,
    ) -> Result<oneshot::Receiver<()>, &'static str> {
        if self.pending.as_ref().is_some_and(Preview::live) {
            return Err("preview busy");
        }
        let (ack, rx) = oneshot::channel();
        self.pending = Some(Preview {
            ticket: bridle_surface::generate_session_token().map_err(|_| "ticket unavailable")?,
            options,
            lease,
            rendered: false,
            ack,
        });
        Ok(rx)
    }

    fn ticket(&mut self, params: &Value) -> Option<&mut Preview> {
        self.pending.as_mut().filter(|p| {
            p.live() && params["ticket"] == p.ticket && self.current["client"] == params["client"]
        })
    }

    pub(super) fn reset(&mut self) {
        self.controls = control::Controls::default();
        self.recovery = Recovery::default();
        self.recovery_unavailable = false;
        self.pending = None;
        self.selections.clear();
        self.current = Value::Null;
    }
}

pub(super) async fn check_actions(
    plugins: &PluginManager,
    binding: bool,
) -> Result<(), (i64, String)> {
    let commands = plugins.list_commands().await;
    for name in ["song.library", "song.render"] {
        if !commands.iter().any(|c| {
            c.plugin_id == "song-to-html"
                && c.name == name
                && (!binding || c.required_capabilities.is_empty())
        }) {
            return Err((
                -32000,
                "renderer unavailable or requires additional permissions".into(),
            ));
        }
    }
    Ok(())
}

impl Daemon {
    pub(super) async fn handle_view(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Value, (i64, String)> {
        let path = canonical_project_path(&params)?;
        let projects = self.projects.read().await;
        let project = projects
            .get(&path)
            .ok_or_else(|| (-32004, "project not mounted".into()))?;
        let api = project.api_surface.clone();
        let view = project.view.clone();
        let plugins = project.plugins.clone();
        let gateway = api.read().await;
        if method == "context.current" {
            return Ok(if gateway.is_some() {
                project.view.read().await.current.clone()
            } else {
                Value::Null
            });
        }
        if project
            .manifest
            .surface
            .web
            .as_ref()
            .and_then(|w| w.ui_plugin.as_deref())
            != Some("songbook-web")
            || !gateway
                .as_ref()
                .is_some_and(|g| params["gateway"] == g.token)
        {
            return Err((-32000, "inactive editor".into()));
        }
        let store = project.store.clone();
        let session = project.session_id.clone();
        drop(projects);
        drop(gateway);
        // The manager rejects duplicate command names across active plugins.
        check_actions(&plugins, params.get("control").is_some()).await?;
        let stale = || (-32000, "stale editor revision".to_string());
        // Never hold project or gateway guards across stdio. Recheck the
        // listener incarnation before publishing any result.
        let active = async || {
            let guard = api.read().await;
            if !guard.as_ref().is_some_and(|g| params["gateway"] == g.token) {
                return Err(stale());
            }
            Ok(guard)
        };
        if method == "songbook.open" {
            let charts = plugins
                .call_command("song.library", json!({}))
                .await
                .map_err(|_| (-32000, "cannot load charts/".to_string()))?;
            let names = charts
                .as_object()
                .ok_or_else(|| (-32000, "invalid library".to_string()))?;
            let _gateway = active().await?;
            let mut editor = view.write().await;
            if editor.selections.is_empty() {
                editor.controls = control::sidecar(&self.view_db, &path, "controls")
                    .and_then(|f| control::Controls::read(&f))
                    .unwrap_or_default();
                let recovery = control::sidecar(&self.view_db, &path, "drafts")
                    .and_then(|f| control::load(&f));
                editor.recovery_unavailable = recovery.is_err();
                editor.recovery = recovery.unwrap_or_default();
            }
            editor.selections = names.keys().cloned().collect();
            if editor.current["selection"]
                .as_str()
                .is_some_and(|s| !names.contains_key(s))
            {
                editor.current = Value::Null;
                editor.pending = None;
                editor.revision += 1;
            }
            let drafts: Vec<_> = editor.recovery.drafts.iter().collect();
            return Ok(
                json!({"charts":charts,"revision":editor.revision,"layout":editor.controls.layout(),
                "saved":{"drafts":drafts,"selection":editor.recovery.selection}}),
            );
        }
        let gateway = active().await?;
        let mut editor = view.write().await;
        let revision = editor.revision;
        if params["revision"].as_u64() != Some(revision) {
            return Err(stale());
        }
        if method == "control.current" {
            if editor.current["client"] != params["client"] {
                return Err(stale());
            }
            return Ok(json!(editor.controls.layout()));
        }
        if method == "preview.pending" {
            if editor.current["client"] != params["client"] {
                return Err(stale());
            }
            return Ok(editor.pending.as_ref().filter(|p| p.live()).map_or(
                Value::Null,
                |p| json!({"ticket":p.ticket,"revision":revision}),
            ));
        }
        if method == "preview.applied" {
            if !editor.ticket(&params).is_some_and(|p| p.rendered) {
                return Err(stale());
            }
            let pending = editor.pending.take().ok_or_else(stale)?;
            pending.ack.send(()).map_err(|_| stale())?;
            return Ok(json!(true));
        }
        if method == "context.publish" {
            let client = require_str(&params, "client")?;
            let selection = require_str(&params, "selection")?;
            if client.is_empty()
                || client.len() > 64
                || !client
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || !editor.selections.iter().any(|s| s == selection)
                || !params["dirty"].is_boolean()
            {
                return Err((-32602, "invalid editor context".into()));
            }
            // Only this selection may change. Never let a stale tab replace
            // a different chart's recovery data with its entire local map.
            let mut recovery_failed = editor.recovery_unavailable;
            if let Some(draft) = params.get("draft")
                && !recovery_failed
            {
                let mut next = editor.recovery.clone();
                next.selection = selection.to_owned();
                if let Some(name) = params["discard_missing"].as_str()
                    && !editor.selections.iter().any(|s| s == name)
                {
                    next.drafts.remove(name);
                }
                if draft.is_null() && params["dirty"] == false {
                    next.drafts.remove(selection);
                } else if let Some(text) = draft
                    .as_str()
                    .filter(|s| s.len() <= 65536 && params["dirty"] == true)
                {
                    next.drafts.insert(selection.to_owned(), text.to_owned());
                } else {
                    recovery_failed = true;
                }
                if next.drafts.len() > 128
                    || next.drafts.values().map(String::len).sum::<usize>() > 1024 * 1024
                {
                    recovery_failed = true;
                }
                if !recovery_failed && next != editor.recovery {
                    let saved = async {
                        let file = control::sidecar(&self.view_db, &path, "drafts")?;
                        control::commit(file, editor.recovery.clone(), next).await
                    }
                    .await;
                    match saved {
                        Ok(snapshot) => editor.recovery = snapshot,
                        Err(_) => recovery_failed = true,
                    }
                }
            }
            editor.revision += 1;
            editor.pending = None;
            editor.current = json!({
                "view": "songbook.editor", "client": client, "selection": selection,
                "dirty": params["dirty"], "revision": editor.revision, "actions": ["song.preview"]
            });
            let mut reply = editor.current.clone();
            if recovery_failed {
                reply["recovery_failed"] = json!(true);
            }
            return Ok(reply);
        }
        let title = editor.current["selection"]
            .as_str()
            .and_then(|name| name.strip_suffix(".txt"))
            .ok_or_else(stale)?
            .to_owned();
        let requested = params.get("ticket").is_some();
        let control = params.get("control");
        let mut args = if let Some(id) = control {
            let layout = editor.controls.layout();
            if requested || editor.current["client"] != params["client"] || id != layout.revision {
                return Err(stale());
            }
            json!({"theme":layout.button.as_ref().ok_or_else(stale)?.theme})
        } else if requested {
            let options = &editor.ticket(&params).ok_or_else(stale)?.options;
            json!({"theme":options["theme"]})
        } else {
            json!({})
        };
        drop(editor);
        drop(gateway);
        let text = require_str(&params, "text")?;
        if text.len() > 65536 {
            return Err((-32602, "draft exceeds 64 KiB".into()));
        }
        args["text"] = json!(text);
        args["title"] = json!(title);
        // Automatic editor refreshes and bridge renders are not clicks. The
        // bridge records its own outcome only after editor acknowledgement.
        let click = if control.is_some() {
            Some((
                learning::Attempt::begin(&store, &session, "button").await,
                learning::theme(&args["theme"]),
            ))
        } else {
            None
        };
        let result = async {
            let rendered = plugins
                .call_command("song.render", args)
                .await
                .map_err(|_| (-32000, "preview failed".to_string()))?;
            let _gateway = active().await?;
            let mut editor = view.write().await;
            if editor.revision != revision
                || control.is_some_and(|id| id != editor.controls.layout().revision)
            {
                return Err(stale());
            }
            let html = require_str(&rendered, "html")?;
            if requested {
                editor.ticket(&params).ok_or_else(stale)?.rendered = true;
            }
            Ok(json!({"html":html,"revision":revision}))
        }
        .await;
        if let Some((attempt, variant)) = click {
            attempt
                .finish("reuse", PREVIEW, variant, result.is_ok(), "pending")
                .await;
        }
        result
    }
}
