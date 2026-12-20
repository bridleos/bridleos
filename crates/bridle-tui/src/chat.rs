use super::AppState;
use super::call_daemon;
use serde_json::{Value, json};
use std::{collections::VecDeque, path::Path};

#[derive(Debug, Clone, Default)]
pub struct Chat {
    pub session: String,
    pub turns: VecDeque<String>,
    pub draft: String,
    pub runs: Vec<(String, String)>,
    pub target: Option<String>,
    pub commands: Vec<String>,
    cursor: u64,
}

impl AppState {
    pub async fn send(&mut self, socket: &Path) {
        if self.chat.draft.trim().is_empty() {
            return;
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
            "topic_prefix":"tui-chat.turn", "after_seq":self.chat.cursor}),
        )
        .await?;
        for event in page["events"].as_array().into_iter().flatten() {
            self.chat.cursor = event["seq"].as_u64().unwrap_or(self.chat.cursor);
            let turn = &event["payload"];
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
