use super::AppState;
use super::call_daemon;
use serde_json::{Value, json};
use std::{collections::VecDeque, path::Path};

#[derive(Debug, Clone, Default)]
pub struct Chat {
    pub session: String,
    pub turns: VecDeque<String>,
    pub draft: String,
    pub pending: Option<Value>,
    pub proposal: Option<Value>,
    pub runs: Vec<(String, String)>,
    pub target: Option<String>,
    pub commands: Vec<String>,
    cursor: u64,
}

impl AppState {
    async fn adapt(&mut self, socket: &Path) -> bridle_rpc::Result<bool> {
        if self.chat.proposal.is_some() {
            let method = match self.chat.draft.trim() {
                "/apply" => "control.confirm",
                "/deny" => "control.decline",
                _ => {
                    self.status_line = "Type /apply or /deny".into();
                    return Ok(true);
                }
            };
            let request = json!({"path":self.project_path,"proposal":self.chat.proposal});
            let response = call_daemon(socket, method, request).await;
            if response.is_ok() || matches!(response, Err(bridle_rpc::RpcError::Remote { .. })) {
                self.chat.draft.clear();
                self.chat.proposal = None;
            }
            response?;
            if method == "control.decline" {
                self.status_line = "Declined; nothing changed".into();
            }
            return Ok(true);
        }
        let path = json!({"path":self.project_path});
        let undo = self.chat.draft.trim() == "/undo";
        if !undo {
            let services = call_daemon(socket, "service.list", path.clone()).await?;
            if !services["services"]
                .as_array()
                .is_some_and(|list| list.iter().any(|s| s["service"] == "adaptation.planner"))
            {
                return Ok(false);
            }
        }
        let target = call_daemon(socket, "context.current", path).await?;
        if target.is_null() {
            if !undo {
                return Ok(false);
            }
            self.status_line = "Open a view and make a selection first".into();
            return Ok(true);
        }
        let request = json!({"path":self.project_path,"target":target,"objective":self.chat.draft,"undo":undo});
        let proposal = match call_daemon(socket, "control.propose", request).await {
            Err(bridle_rpc::RpcError::Remote { code: -32041, .. }) if !undo => return Ok(false),
            other => other?,
        };
        if proposal.is_null() {
            return Ok(false);
        }
        self.chat.draft.clear();
        if proposal["diff"] == json!({}) {
            self.status_line = "View unchanged · no pending diff".into();
        } else {
            self.chat.proposal = Some(proposal);
        }
        Ok(true)
    }

    async fn claude(&mut self, socket: &Path) -> bridle_rpc::Result<()> {
        if let Some(request) = self.chat.pending.as_ref() {
            let id = request["run_id"].as_str().unwrap_or_default();
            let decision = if self.chat.draft == format!("/send {id}") {
                "agent.approve"
            } else if self.chat.draft == "/deny" {
                "agent.deny"
            } else {
                self.status_line = "Confirm this run or type /deny".into();
                return Ok(());
            };
            let params = if decision == "agent.deny" {
                json!({"path":self.project_path, "run_id":id})
            } else {
                request.clone()
            };
            let result = call_daemon(socket, decision, params).await?;
            self.chat.pending = None;
            self.chat.draft.clear();
            self.status_line =
                format!("Claude: {}", result["status"].as_str().unwrap_or("unknown"));
            return Ok(());
        }
        let objective = self.chat.draft.strip_prefix("/claude ").unwrap_or_default();
        let c = call_daemon(socket, "context.current", json!({"path":self.project_path})).await?;
        if c.is_null() {
            self.status_line = "Select a Songbook chart first".into();
            return Ok(());
        }
        let r = call_daemon(socket, "agent.start",json!({"path":self.project_path,"objective":objective,
            "provider":"agent-claude-code","bridge":{"client":c["client"],"revision":c["revision"],"tools":["context.current","song.preview"]}})).await?;
        if r["status"] != "blocked" || !r["run_id"].is_string() {
            self.status_line = "Expected a pending Claude disclosure request".into();
            return Ok(());
        }
        self.chat.pending = Some(
            json!({"path":self.project_path,"run_id":r["run_id"],"consent":{
            "destination":"Anthropic Claude","data":["objective","selection metadata","preview status"],
            "objective":objective,"selection":c["selection"]}}),
        );
        self.chat.draft.clear();
        Ok(())
    }

    pub async fn send(&mut self, socket: &Path) {
        if self.chat.draft.trim().is_empty() {
            return;
        }
        if self.chat.pending.is_some()
            || (self.chat.proposal.is_none() && self.chat.draft.starts_with("/claude "))
        {
            if let Err(e) = self.claude(socket).await {
                self.status_line = e.to_string();
            }
            return;
        }
        match self.adapt(socket).await {
            Ok(true) => return,
            Err(e) => {
                self.status_line = e.to_string();
                return;
            }
            Ok(false) => (),
        }
        let params = json!({"topic":"tui-chat.turn", "payload":{
            "project_path":self.project_path,"session":self.chat.session,"message":self.chat.draft
        }});
        match call_daemon(socket, "events.emit", params).await {
            Ok(_) => self.chat.draft.clear(),
            Err(e) => self.status_line = e.to_string(),
        }
    }

    pub async fn sync_chat(&mut self, socket: &Path) -> bridle_rpc::Result<()> {
        let page = call_daemon(
            socket,
            "events.list",
            json!({"path":self.project_path,
            "after_seq":self.chat.cursor}),
        )
        .await?;
        for event in page["events"].as_array().into_iter().flatten() {
            self.chat.cursor = event["seq"].as_u64().unwrap_or(self.chat.cursor);
            let turn = &event["payload"];
            if event["topic"] == "control.changed"
                && event["project_path"] == self.project_path
                && turn["session"] == self.chat.session
            {
                self.status_line = match turn["layout"]["button"]["label"].as_str() {
                    Some(label) => format!("Installed {label} · /undo"),
                    None => "Restored previous view".into(),
                };
                self.chat.turns.push_back(self.status_line.clone());
                if self.chat.turns.len() > 100 {
                    self.chat.turns.pop_front();
                }
            }
            if event["topic"] == "tui-chat.turn"
                && event["project_path"] == self.project_path
                && turn["session"] == self.chat.session
                && let Some(text) = turn["message"].as_str()
            {
                let text: String = text
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(2048)
                    .collect();
                self.chat
                    .turns
                    .push_back(format!("You: {text}\nOffline fixture: I heard “{text}”"));
                if self.chat.turns.len() > 100 {
                    self.chat.turns.pop_front();
                }
            }
        }
        let list = call_daemon(socket, "agent.list", json!({"path":self.project_path})).await?;
        if let Some(pending) = &self.chat.pending
            && list["runs"].as_array().is_some_and(|runs| {
                !runs
                    .iter()
                    .any(|r| r["run_id"] == pending["run_id"] && r["status"] == "blocked")
            })
        {
            if self.chat.draft == "/deny" || self.chat.draft.starts_with("/send ") {
                self.chat.draft.clear();
            }
            self.chat.pending = None;
        }
        self.chat.runs = list["runs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|run| {
                Some((
                    run["run_id"].as_str()?.into(),
                    run["status"].as_str()?.into(),
                ))
            })
            .collect();
        self.chat
            .runs
            .sort_by_key(|(_, status)| status != "running");
        Ok(())
    }

    pub async fn palette(&mut self, socket: &Path) {
        // Freeze the displayed target. Never redirect cancellation to a newer run.
        self.chat.target = self
            .chat
            .runs
            .first()
            .filter(|(_, s)| s == "running")
            .map(|(id, _)| id.clone());
        self.chat.commands = [
            "cancel",
            "refresh",
            "inspect",
            "layout inspect",
            "layout reload",
            "layout preview sidebar",
            "layout preview bottom",
            "layout apply",
            "layout discard",
            "layout undo",
        ]
        .map(str::to_owned)
        .to_vec();
        match call_daemon(socket, "command.list", json!({"path":self.project_path})).await {
            Ok(list) => self.chat.commands.extend(
                list["commands"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["name"].as_str().map(str::to_owned)),
            ),
            Err(e) => self.status_line = e.to_string(),
        }
    }

    pub async fn cancel(&mut self, socket: &Path, explicit: Option<&str>) {
        let Some(id) = explicit.or(self.chat.target.as_deref()) else {
            self.status_line = "No active run".into();
            return;
        };
        let params = json!({"path":self.project_path,"run_id":id});
        self.status_line = match call_daemon(socket, "agent.cancel", params).await {
            Ok(v) if v["cancelling"] == Value::Bool(true) => format!("Cancelling {id}"),
            Ok(_) => "Run no longer active".into(),
            Err(e) => e.to_string(),
        };
    }
}
