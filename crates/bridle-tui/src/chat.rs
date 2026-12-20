use super::AppState;
use super::call_daemon;
use serde_json::{Value, json};
use std::{collections::VecDeque, path::Path};
#[path = "../../../plugins/tool-transpose/intent.rs"]
mod intent;

// Invoke only the sibling launcher, never project executables or chat-supplied
// flags. Executable approval deliberately stays on the separate CLI path.
fn review_command(socket: &Path, project: &str) -> std::io::Result<tokio::process::Command> {
    let cli = std::env::current_exe()?.with_file_name("bridleos");
    let mut cmd = tokio::process::Command::new(cli);
    cmd.arg("--socket")
        .arg(socket)
        .args(["--no-autostart", "tool", intent::REQUEST])
        .current_dir(project)
        .kill_on_drop(true);
    Ok(cmd)
}

async fn review_tool(socket: &Path, project: &str) -> Option<String> {
    let mut cmd = review_command(socket, project).ok()?;
    let output = tokio::time::timeout(std::time::Duration::from_secs(8), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        let msg = String::from_utf8_lossy(&output.stderr);
        let reason = if msg.contains("permission") || msg.contains("disabled plugins") {
            "permission or configuration blocked"
        } else {
            "check the local catalog, bwrap and Python"
        };
        return Some(format!(
            "Tool unavailable: {reason}. Run bridleos tool {} for details",
            intent::REQUEST
        ));
    }
    let reply: Value = serde_json::from_slice(&output.stdout).ok()?;
    let request = intent::REQUEST;
    match reply["status"].as_str()? {
        "available" => Some(format!(
            "Tool available: bridleos tool {request} --args JSON"
        )),
        "verified" => Some(format!(
            "Isolated tests passed. Review unsandboxed process.spawn and code with bridleos tool {request}. To trust this bundle: bridleos tool {request} --approve {}",
            reply["sha256"].as_str()?
        )),
        _ => None,
    }
}

#[derive(Debug, Clone, Default)]
pub struct Chat {
    pub session: String,
    pub turns: VecDeque<String>,
    pub draft: String,
    pub pending: Option<Value>,
    pub proposal: Option<Value>,
    pub suggestion: Option<String>,
    pub shortcut: Option<String>,
    last_reflection: Option<std::time::Instant>,
    pub runs: Vec<(String, String)>,
    pub target: Option<String>,
    pub commands: Vec<String>,
    cursor: u64,
}

fn provider_request(draft: &str) -> Option<(&'static str, &str)> {
    let (command, objective) = draft.split_once(' ')?;
    let provider = match command {
        "/claude" => "agent-claude-code",
        "/codex" => "agent-codex",
        "/route" => "agent-router",
        _ => return None,
    };
    Some((provider, objective))
}

#[test]
fn preview_commands_select_only_the_requested_provider() {
    assert_eq!(
        provider_request("/codex show this"),
        Some(("agent-codex", "show this"))
    );
    assert_eq!(
        provider_request("/route preview"),
        Some(("agent-router", "preview"))
    );
    assert_eq!(
        provider_request("/claude show"),
        Some(("agent-claude-code", "show"))
    );
    assert_eq!(provider_request("/codex-other show"), None);
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn tool_request_never_becomes_consent_or_an_echo() {
    let mut app = AppState::new("/nonexistent-project".into());
    app.chat.draft = "Can I transpose chords? --approve yes".into();
    let cmd = review_command(Path::new("/socket"), "/project").unwrap();
    assert_eq!(
        cmd.as_std().get_args().collect::<Vec<_>>(),
        ["--socket", "/socket", "--no-autostart", "tool", "transpose"]
    );
    app.send(Path::new("/nonexistent-socket")).await;
    assert!(
        app.chat
            .turns
            .back()
            .is_some_and(|t| t.contains("Tool unavailable"))
    );
    assert!(app.chat.draft.is_empty());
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
                self.chat.suggestion = None;
                self.chat.last_reflection = None;
            }
            response?;
            if method == "control.decline" {
                self.status_line = "Declined; nothing changed".into();
            }
            return Ok(true);
        }
        let path = json!({"path":self.project_path});
        if self.chat.draft.trim() == "/remove-shortcut" {
            let prefs = call_daemon(
                socket,
                "learning.preferences",
                json!({"path":self.project_path,"slot":"palette","patch":{}}),
            )
            .await?;
            if prefs["shortcut"].is_string() {
                call_daemon(
                    socket,
                    "learning.preferences",
                    json!({"path":self.project_path,"slot":"palette","patch":{"shortcut":null,"declined":true}}),
                )
                .await?;
                self.chat.shortcut = None;
                self.status_line = "Shortcut removed · /reconsider palette to reset".into();
            } else {
                self.status_line = "No active shortcut".into();
            }
            self.chat.draft.clear();
            return Ok(true);
        }
        if matches!(
            self.chat.draft.trim(),
            "/reconsider" | "/reconsider palette"
        ) {
            let mut request = json!({"path":self.project_path,"patch":{"declined":false}});
            if self.chat.draft.trim() == "/reconsider palette" {
                request["slot"] = json!("palette");
            }
            call_daemon(socket, "learning.preferences", request).await?;
            self.chat.draft.clear();
            self.status_line = "Suggestion rejection cleared · /reflect to review".into();
            return Ok(true);
        }
        if self.chat.draft.trim() == "/reflect" {
            let target = call_daemon(socket, "context.current", path).await?;
            let offer = call_daemon(
                socket,
                "learning.reflect",
                json!({"path":self.project_path,"target":target}),
            )
            .await?;
            self.chat.draft.clear();
            self.chat.suggestion = None;
            if offer["id"].is_string() {
                self.chat.proposal = Some(offer);
            } else if offer["suppressed"] == "declined" {
                self.status_line = "Previously declined · /reconsider to reset".into();
            } else if let Some(reason) = offer["suppressed"].as_str() {
                self.status_line = format!("Suggestion paused: {reason} · learning.preferences");
            } else {
                self.status_line = "No pending suggestion".into();
            }
            return Ok(true);
        }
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

    async fn preview_provider(&mut self, socket: &Path) -> bridle_rpc::Result<()> {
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
                json!({"path":self.project_path,"run_id":id,"consent":request["consent"]})
            };
            let result = call_daemon(socket, decision, params).await?;
            self.chat.pending = None;
            self.chat.draft.clear();
            self.status_line = format!(
                "Preview: {}",
                result["status"].as_str().unwrap_or("unknown")
            );
            return Ok(());
        }
        let Some((provider, objective)) = provider_request(&self.chat.draft) else {
            return Ok(());
        };
        let c = call_daemon(socket, "context.current", json!({"path":self.project_path})).await?;
        if c.is_null() {
            self.status_line = "Select a Songbook chart first".into();
            return Ok(());
        }
        let r = call_daemon(socket, "agent.start",json!({"path":self.project_path,"objective":objective,
            "provider":provider,"bridge":{"client":c["client"],"revision":c["revision"],"tools":["context.current","song.preview"]}})).await?;
        let route = &r["route"];
        let destination = match route["provider"].as_str() {
            Some("agent-codex") => "OpenAI Codex",
            Some("agent-claude-code") => "Anthropic Claude",
            _ => "",
        };
        if route["eligible"] != true
            || r["status"] != "blocked"
            || !r["run_id"].is_string()
            || destination.is_empty()
            || route["destination"] != destination
            || (provider != "agent-router" && route["provider"] != provider)
        {
            if r["status"] == "blocked" && r["run_id"].is_string() && r["deduplicated"] == false {
                call_daemon(
                    socket,
                    "agent.deny",
                    json!({"path":self.project_path,"run_id":r["run_id"]}),
                )
                .await?;
            }
            self.status_line = if route["eligible"] == false {
                "Provider blocked: native tool isolation unavailable; nothing sent".into()
            } else {
                "Expected a matching pending disclosure request".into()
            };
            return Ok(());
        }
        self.chat.pending = Some(
            json!({"path":self.project_path,"run_id":r["run_id"],"reason":route["reason"],"consent":{
            "destination":destination,"data":["objective","selection metadata","preview status"],
            "objective":objective,"selection":c["selection"]}}),
        );
        self.chat.draft.clear();
        Ok(())
    }

    pub async fn send(&mut self, socket: &Path) {
        if self.chat.draft.trim().is_empty() {
            return;
        }
        if self.chat.pending.is_some() || provider_request(&self.chat.draft).is_some() {
            if self.chat.pending.is_none() && self.chat.proposal.is_some() {
                self.status_line = "Resolve the proposed change first".into();
                return;
            }
            if let Err(e) = self.preview_provider(socket).await {
                self.status_line = e.to_string();
            }
            return;
        }
        if cfg!(target_os = "linux")
            && self.chat.proposal.is_none()
            && intent::matches(&self.chat.draft)
        {
            let message = review_tool(socket, &self.project_path)
                .await
                .unwrap_or_else(|| {
                    format!(
                        "Tool unavailable. Launcher missing, timed out or invalid reply: bridleos tool {}",
                        intent::REQUEST
                    )
                });
            self.chat.draft.clear();
            self.chat.turns.push_back(message);
            if self.chat.turns.len() > 100 {
                self.chat.turns.pop_front();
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
        // Sample the live catalog and evidence together. Replace one passive
        // hint rather than posting chat turns or taking over the input.
        if self
            .chat
            .last_reflection
            .is_none_or(|t| t.elapsed().as_secs() >= 2)
        {
            let report = tokio::time::timeout(
                std::time::Duration::from_millis(150),
                call_daemon(
                    socket,
                    "learning.reflect",
                    json!({"path":self.project_path}),
                ),
            )
            .await
            .ok()
            .and_then(Result::ok);
            self.chat.suggestion = report
                .as_ref()
                .and_then(|v| v["reason"].as_str())
                .map(str::to_owned);
            if let Some(report) = report {
                self.chat.shortcut = report["shortcut"]["label"].as_str().map(str::to_owned);
            }
            self.chat.last_reflection = Some(std::time::Instant::now());
        }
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
