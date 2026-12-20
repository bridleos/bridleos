//! The editor owns the buffer. Only a published selection and its generation
//! survive a request; drafts never enter command history, traces or events.
use super::{Daemon, canonical_project_path, require_str};
use serde_json::{Value, json};

pub(super) const METHODS: &[&str] = &["songbook.open", "context.publish", "song.preview"];

#[derive(Default)]
pub(super) struct Editor {
    revision: u64,
    selections: Vec<String>,
    current: Value,
}

impl Editor {
    pub(super) fn reset(&mut self) {
        self.selections.clear();
        self.current = Value::Null;
    }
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
        drop(projects);
        drop(gateway);
        // The manager rejects duplicate command names across active plugins.
        let commands = plugins.list_commands().await;
        for name in ["song.library", "song.render"] {
            if !commands
                .iter()
                .any(|c| c.plugin_id == "song-to-html" && c.name == name)
            {
                return Err((
                    -32000,
                    "approve song-to-html before opening the editor".into(),
                ));
            }
        }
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
            editor.selections = names.keys().cloned().collect();
            if editor.current["selection"]
                .as_str()
                .is_some_and(|s| !names.contains_key(s))
            {
                editor.current = Value::Null;
                editor.revision += 1;
            }
            return Ok(json!({"charts":charts,"revision":editor.revision}));
        }
        let gateway = active().await?;
        let mut editor = view.write().await;
        let revision = editor.revision;
        if params["revision"].as_u64() != Some(revision) {
            return Err(stale());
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
            editor.revision += 1;
            editor.current = json!({
                "view": "songbook.editor", "client": client, "selection": selection,
                "dirty": params["dirty"], "revision": editor.revision, "actions": ["song.preview"]
            });
            return Ok(editor.current.clone());
        }
        let title = editor.current["selection"]
            .as_str()
            .and_then(|name| name.strip_suffix(".txt"))
            .ok_or_else(stale)?
            .to_owned();
        drop(editor);
        drop(gateway);
        let text = require_str(&params, "text")?;
        if text.len() > 65536 {
            return Err((-32602, "draft exceeds 64 KiB".into()));
        }
        let args = json!({"text":text,"title":title,"theme":"dark"});
        let rendered = plugins
            .call_command("song.render", args)
            .await
            .map_err(|_| (-32000, "preview failed".to_string()))?;
        let _gateway = active().await?;
        if view.read().await.revision != revision {
            return Err(stale());
        }
        Ok(json!({"html":require_str(&rendered,"html")?,"revision":revision}))
    }
}
