//! A grant is a connection, not a run id or an RPC bearer credential. Serve
//! inline with the executor future so returning or cancelling drops all calls.
use super::*;
use bridle_plugin::bridge::McpSession;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;
use tokio::io::AsyncReadExt;

const TOOLS: &[&str] = &[
    "project.inspect",
    "context.current",
    "ui.inspect",
    "skill.search",
    "skill.read",
    view::PREVIEW,
];

pub(super) struct Grant {
    requested: tokio::sync::Mutex<Option<&'static str>>,
    session_id: String,
    store: Arc<ProjectStore>,
    tools: Vec<String>,
    ttl: Duration,
    project: String,
    api: Arc<RwLock<Option<SurfaceHandle>>>,
    editor: Arc<RwLock<view::Editor>>,
    context: Value,
}

impl Grant {
    pub(super) fn selection(&self) -> &Value {
        &self.context["selection"]
    }

    pub(super) fn lifetime(&self) -> Duration {
        self.ttl
    }

    pub(super) fn tools(&self) -> &[String] {
        &self.tools
    }
    pub(super) async fn capture(
        p: &MountedProject,
        target: &Value,
        objective: &str,
    ) -> Result<Self, (i64, String)> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Target {
            client: String,
            revision: u64,
            #[serde(default = "default_ttl")]
            ttl_seconds: u64,
            #[serde(default = "default_tools")]
            tools: Vec<String>,
        }
        fn default_ttl() -> u64 {
            300
        }
        fn default_tools() -> Vec<String> {
            TOOLS.iter().copied().map(String::from).collect()
        }
        let target: Target = serde_json::from_value(target.clone())
            .map_err(|_| (-32602, "invalid bridge target".to_string()))?;
        let ttl = target.ttl_seconds;
        let tools = target.tools;
        let api = p.api_surface.read().await;
        let context = p.view.read().await.current.clone();
        if api.is_none()
            || context.is_null()
            || context["client"] != target.client
            || context["revision"] != target.revision
            || !(1..=300).contains(&ttl)
            || tools.is_empty()
            || tools.len() > TOOLS.len()
            || tools
                .iter()
                .enumerate()
                .any(|(i, t)| !TOOLS.contains(&t.as_str()) || tools[..i].contains(t))
        {
            return Err((-32602, "stale or invalid bridge target".into()));
        }
        Ok(Self {
            requested: tokio::sync::Mutex::new(learning::policy::requested_theme(objective)),
            session_id: p.session_id.clone(),
            store: p.store.clone(),
            ttl: Duration::from_secs(ttl),
            tools,
            project: p.name.clone(),
            api: p.api_surface.clone(),
            editor: p.view.clone(),
            context,
        })
    }

    pub(super) async fn current(&self) -> bool {
        self.api.read().await.is_some() && self.editor.read().await.current == self.context
    }

    async fn invoke(
        &self,
        name: &str,
        args: Value,
        plugins: &PluginManager,
        lease: &Lease,
    ) -> Result<Value, &'static str> {
        if !lease.live() || !self.tools.iter().any(|t| t == name) || !self.current().await {
            return Err("stale grant");
        }
        let mut context = self.context.clone();
        if !self.tools.iter().any(|t| t == view::PREVIEW) {
            context["actions"] = json!([]);
        }
        match name {
            "project.inspect" => Ok(json!({"name":self.project})),
            "context.current" => Ok(context),
            "ui.inspect" => Ok(json!({"view":context["view"],"actions":context["actions"]})),
            "skill.search" | "skill.read" => plugins
                .call_service_command("skill.provider", name, args)
                .await
                .map_err(|_| "skill unavailable"),
            view::PREVIEW => {
                let mut editor = self.editor.write().await;
                if editor.current != self.context || !lease.live() {
                    return Err("stale grant");
                }
                let ack = editor.request_preview(args, lease.clone())?;
                drop(editor);
                tokio::time::timeout(Duration::from_secs(5), ack)
                    .await
                    .map_err(|_| "preview unavailable")?
                    .map_err(|_| "preview superseded")?;
                Ok(json!({"revision":self.context["revision"]}))
            }
            _ => Err("not permitted"),
        }
    }

    async fn observed_preview(
        &self,
        args: Value,
        plugins: &PluginManager,
        lease: &Lease,
    ) -> Result<Value, &'static str> {
        let mut requested = self.requested.lock().await;
        let variant = learning::theme(&args["theme"]);
        let explicit = variant.is_some() && *requested == variant;
        let origin = if explicit { "request" } else { "agent" };
        let attempt = learning::Attempt::begin(&self.store, &self.session_id, origin).await;
        let result = self.invoke(view::PREVIEW, args, plugins, lease).await;
        // Only one acknowledged callback can satisfy a given user objective.
        if explicit && result.is_ok() {
            *requested = None;
        }
        attempt
            .finish(
                "temporary",
                view::PREVIEW,
                variant,
                result.is_ok(),
                "pending",
            )
            .await;
        result
    }

    /// No raw daemon dispatch. Validate against discovery AND the closed host
    /// allowlist. Record only operation names and revisions, never buffers.
    pub(super) async fn serve(
        &self,
        listener: UnixListener,
        nonce: &str,
        mut proof: Option<&mut PreviewProof>,
        mut session: McpSession,
        lease: Lease,
        plugins: &PluginManager,
        store: &ProjectStore,
    ) -> std::io::Result<()> {
        let (stream, _) = listener.accept().await?;
        drop(listener);
        let (rx, mut tx) = stream.into_split();
        let mut reader = BufReader::new(rx);
        let mut auth = vec![0; nonce.len()];
        reader.read_exact(&mut auth).await?;
        if auth != nonce.as_bytes() {
            return Ok(());
        }

        for _ in 0..64 {
            let mut line = String::new();
            (&mut reader).take(16384).read_line(&mut line).await?;
            if !line.ends_with('\n') || !lease.live() {
                break;
            }
            let Ok(request) = serde_json::from_str::<Value>(&line) else {
                break;
            };
            let call = request["method"] == "tools/call";
            let operation = request["params"]["name"]
                .as_str()
                .filter(|name| TOOLS.contains(name))
                .unwrap_or("unlisted")
                .to_owned();
            let mut event = json!({"tool":operation,"revision":self.context["revision"]});
            if call
                && store
                    .append_run_event(&lease.run, "run.callback.attempt", &event)
                    .await
                    .is_err()
            {
                break;
            }
            let mut invoked = false;
            let mut theme = Value::Null;
            let reply = session
                .reply(request, async |name, args| {
                    if let Some(p) = proof.as_ref() {
                        if name == "context.current" && !p.inspected && self.current().await && lease.live() {
                            invoked = true;
                            return Ok(json!({"selection":self.selection(), "dirty":self.context["dirty"], "revision":self.context["revision"]}));
                        }
                        if name != view::PREVIEW || !p.inspected || !p.theme.is_null() || !lease.live() {
                            return Err("inspect once before one preview");
                        }
                        let requested = args["theme"].clone();
                        if !matches!(requested.as_str(), Some("dark" | "light")) {
                            return Err("invalid theme");
                        }
                        invoked = true;
                        let result = self.observed_preview(args, plugins, &lease).await?;
                        // Only the editor's acknowledgement can produce proof.
                        theme = requested;
                        return Ok(result);
                    }
                    invoked = true;
                    if name == view::PREVIEW {
                        return self.observed_preview(args, plugins, &lease).await;
                    }
                    self.invoke(name, args, plugins, &lease).await
                })
                .await;
            if call {
                let kind = if invoked {
                    "run.callback"
                } else {
                    "run.callback.denied"
                };
                event["ok"] = json!(
                    invoked
                        && reply.as_ref().is_some_and(
                            |r| r.get("result").is_some() && r["result"]["isError"] != true
                        )
                );
                if !theme.is_null() {
                    event["theme"] = theme.clone();
                }
                if store
                    .append_run_event(&lease.run, kind, &event)
                    .await
                    .is_err()
                {
                    break;
                }
            }
            if !lease.live() {
                break;
            }
            if event["ok"] == true
                && let Some(p) = proof.as_deref_mut()
            {
                if operation == "context.current" {
                    p.inspected = true;
                }
                if operation == view::PREVIEW {
                    p.theme = theme;
                }
            }
            if let Some(reply) = reply {
                tx.write_all(format!("{reply}\n").as_bytes()).await?;
            }
        }
        Ok(())
    }

    pub(super) async fn execute(
        &self,
        plugins: &PluginManager,
        store: &ProjectStore,
        mut exec: Value,
        mut cancel: watch::Receiver<bool>,
        started: Instant,
    ) -> bridle_plugin::Result<Value> {
        let deadline = started
            + self.ttl.min(Duration::from_secs(
                exec["timeout_secs"].as_u64().unwrap_or(0),
            ));
        let invalid = || bridle_plugin::PluginError::Protocol {
            plugin_id: "mcp.server".into(),
            message: "invalid or stale grant".into(),
        };
        let catalog = tokio::select! {
            _=cancel.changed()=>return Err(invalid()),
            _=tokio::time::sleep_until(deadline.into())=>return Err(invalid()),
            res=plugins.call_service_command("mcp.server","mcp.describe",json!({}))=>res?,
        };
        let session = McpSession::new(catalog, &self.tools).ok_or_else(invalid)?;
        if !self.current().await || *cancel.borrow() || Instant::now() >= deadline {
            return Err(invalid());
        }
        let dir = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .prefix("bridle-mcp-")
            .tempdir()?;
        let socket = dir.path().canonicalize()?.join("mcp");
        let listener = UnixListener::bind(&socket)?;
        let nonce = bridle_surface::generate_session_token().map_err(|_| invalid())?;
        exec["mcp_endpoint"] = json!(socket);
        exec["mcp_nonce"] = json!(nonce);
        let lease = Lease {
            run: exec["run_id"].as_str().ok_or_else(invalid)?.to_owned(),
            cancel: cancel.clone(),
            deadline,
        };
        let serving = self.serve(listener, &nonce, None, session, lease, plugins, store);
        let running = plugins.call_service_command("exec.sandbox", "sandbox.exec", exec);
        tokio::pin!(running);
        // A closed transport must not bypass execution status or cleanup.
        tokio::select! {
            biased;
            _=cancel.changed()=>(),
            _=tokio::time::sleep_until(deadline.into())=>(),
            result=&mut running=>return result,
            _=serving=>(),
        }
        running.await
    }
}

#[derive(Default)]
pub(super) struct PreviewProof {
    inspected: bool,
    pub(super) theme: Value,
}

#[derive(Clone)]
pub(super) struct Lease {
    pub(super) run: String,
    pub(super) cancel: watch::Receiver<bool>,
    pub(super) deadline: Instant,
}
impl Lease {
    pub(super) fn live(&self) -> bool {
        Instant::now() < self.deadline
            && !*self.cancel.borrow()
            && self.cancel.has_changed().is_ok()
    }
}
