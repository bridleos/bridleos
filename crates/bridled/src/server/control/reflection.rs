//! Local user preferences are not observations or executable bindings.
use super::*;
use learning::policy;

#[test]
fn reconcile_new_default_preserves_edits_and_explicit_pin() {
    let mut prefs = Preferences {
        baseline: Some("Preview".into()),
        label: Some("Preview".into()),
        ..Default::default()
    };
    assert_eq!(prefs.reconcile("Stage preview"), "Stage preview");
    prefs.label_pinned = true;
    assert_eq!(prefs.reconcile("Stage preview"), "Preview");
    prefs.label_pinned = false;
    prefs.label = Some("Gig".into());
    assert_eq!(prefs.reconcile("Stage preview"), "Gig");
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Preferences {
    baseline: Option<String>,
    label: Option<String>,
    label_pinned: bool,
    pinned: bool,
    declined: bool,
    quiet_until: u64,
    // Only a label, never an executable command from disk.
    #[serde(skip_serializing_if = "Option::is_none")]
    shortcut: Option<String>,
}

impl Preferences {
    fn show_shortcut(&self, offer: &mut Value) -> Result<(), Error> {
        if let Some(label) = &self.shortcut {
            if !valid_label(label) {
                return Err(conflict());
            }
            offer["shortcut"] = json!({"label":label,"action":policy::PALETTE.action});
        }
        Ok(())
    }
    fn reconcile<'a>(&'a self, next: &'a str) -> &'a str {
        match self.label.as_deref() {
            Some(current) if self.label_pinned || Some(current) != self.baseline.as_deref() => {
                current
            }
            _ => next,
        }
    }
}

pub(super) async fn update(
    file: &Path,
    patch: &Value,
    pattern: policy::Pattern,
) -> Result<Value, Error> {
    let old: Preferences = load(file)?;
    let mut value = json!(old);
    let invalid = || (-32602, "Invalid suggestion preference".into());
    for (key, v) in patch.as_object().ok_or_else(invalid)? {
        if key == "baseline" || (key == "shortcut" && (!v.is_null() || old.shortcut.is_none())) {
            return Err(invalid());
        }
        value[key] = v.clone();
    }
    let mut next: Preferences = serde_json::from_value(value).map_err(|_| invalid())?;
    if next.label.as_deref().is_some_and(|l| !valid_label(l)) {
        return Err(invalid());
    }
    if patch.get("label").is_some() {
        next.baseline = next.label.as_ref().map(|_| pattern.label.into());
    }
    if next.label_pinned && next.label.is_none() {
        return Err(invalid());
    }
    if next == old {
        return Ok(json!(old));
    }
    Ok(json!(commit(file.to_owned(), old, next).await?))
}

pub(super) async fn report(
    store: &ProjectStore,
    available: bool,
    prefs: &Preferences,
    pattern: policy::Pattern,
) -> Result<Value, Error> {
    let Some(epoch) = store.learning_epoch().await.map_err(|_| unavailable())? else {
        return Ok(json!({"diff":{}}));
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| unavailable())?
        .as_secs();
    let rows = store
        .evidence(i64::MAX, 100)
        .await
        .map_err(|_| unavailable())?;
    let mut offer = policy::reflect(&rows, available, prefs.reconcile(pattern.label), pattern);
    offer["epoch"] = json!(epoch);
    if offer["diff"].get("add").is_some()
        && (prefs.pinned || prefs.declined || now < prefs.quiet_until)
    {
        let why = if prefs.pinned {
            "pinned"
        } else if now < prefs.quiet_until {
            "quiet"
        } else {
            "declined"
        };
        return Ok(json!({"diff":{},"epoch":epoch,"metrics":offer["metrics"],"suppressed":why}));
    }
    if let Some(add) = offer["diff"].get_mut("add") {
        if add["binding"] == "palette" {
            if add["action"] != policy::PALETTE.action
                || !add["label"].as_str().is_some_and(valid_label)
            {
                return Err(conflict());
            }
            offer["permissions"] = json!([]);
            return Ok(offer);
        }
        let button: Button = serde_json::from_value(add.clone()).map_err(|_| conflict())?;
        if !button.valid() {
            return Err(conflict());
        }
        *add = json!(button);
    }
    Ok(offer)
}

// One pending review per project. Repeated reads of the same proposal share
// an ID. Don't displace a deliberate planner request for the current target.
fn stage(controls: &mut Controls, mut offer: Value) -> Result<Value, Error> {
    offer["origin"] = json!("reflection");
    offer["permissions"] = json!([]);
    if let Some(previous) = &controls.staged {
        if previous["origin"] != "reflection"
            && (offer["scope"] == "palette" || previous["target"] == offer["target"])
        {
            return Err(conflict());
        }
        offer["id"] = previous["id"].clone();
        if *previous == offer {
            return Ok(offer);
        }
    }
    offer["id"] = json!(session::new_id());
    controls.staged = Some(offer.clone());
    Ok(offer)
}

#[test]
fn palette_review_is_stable_and_does_not_displace_a_planner_request() {
    let mut controls = Controls::default();
    let offer = json!({"scope":"palette","diff":{"add":{"label":"Ping"}}});
    let first = stage(&mut controls, offer.clone()).unwrap();
    assert_eq!(stage(&mut controls, offer.clone()).unwrap(), first);
    let planner = json!({"scope":"project view","id":"planner"});
    controls.staged = Some(planner.clone());
    assert!(stage(&mut controls, offer).is_err());
    assert_eq!(controls.staged, Some(planner));
}

impl Daemon {
    pub(in crate::server) async fn reflect(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Value, Error> {
        let path = canonical_project_path(&params)?;
        let projects = self.projects.read().await;
        let p = projects.get(&path).ok_or_else(conflict)?;
        let (admin, plugins, api, view, store) = (
            p.learning_admin.clone(),
            p.plugins.clone(),
            p.api_surface.clone(),
            p.view.clone(),
            p.store.clone(),
        );
        let session_id = p.session_id.clone();
        drop(projects);
        let _guard = admin.lock().await;
        let renderer = view::check_actions(&plugins, true).await.is_ok();
        let has_shortcut_provider = policy::palette_available(&plugins.list_commands().await);
        let mut palette = !renderer && has_shortcut_provider;
        if method == "learning.preferences"
            && let Some(slot) = params.get("slot")
        {
            palette = match slot.as_str() {
                Some("palette") => true,
                Some("view") => false,
                _ => return Err((-32602, "Unknown suggestion slot".into())),
            };
        }
        let pattern = if palette {
            policy::PALETTE
        } else {
            policy::VIEW
        };
        let file = sidecar(
            &self.view_db,
            &path,
            if palette { "palette" } else { "suggestions" },
        )?;
        if method == "learning.preferences" {
            if palette && params["patch"].get("shortcut") == Some(&Value::Null) {
                let attempt = learning::Attempt::begin(&store, &session_id, "review").await;
                let result = update(&file, &params["patch"], pattern).await?;
                attempt
                    .finish("confirm", "shortcut.remove", None, true, "undone")
                    .await;
                self.event_log
                    .push(Event::new(
                        "shortcut.changed",
                        "bridled",
                        json!({"project_path":path,"session":session_id,"installed":false}),
                    ))
                    .await;
                return Ok(result);
            }
            return update(&file, &params["patch"], pattern).await;
        }
        let prefs: Preferences = load(&file)?;
        if palette {
            let mut offer = report(&store, prefs.shortcut.is_none(), &prefs, pattern).await?;
            prefs.show_shortcut(&mut offer)?;
            let confirm = method == "control.confirm";
            if !confirm && params.get("target") != Some(&Value::Null) {
                return Ok(offer);
            }
            if offer["diff"].get("add").is_none() {
                return if confirm { Err(conflict()) } else { Ok(offer) };
            }
            offer["scope"] = json!("palette");
            offer["origin"] = json!("reflection");
            offer["session"] = json!(session_id);
            let mut editor = view.write().await;
            if !confirm {
                return stage(&mut editor.controls, offer);
            }
            let staged = &mut editor.controls.staged;
            // The submitted proposal must be exact. Recheck eligibility and
            // the effective diff, not incidental changes in the running count.
            let reviewed = staged.as_ref().ok_or_else(conflict)?;
            if params["proposal"] != *reviewed
                || reviewed["session"] != session_id
                || reviewed["epoch"] != offer["epoch"]
                || reviewed["diff"] != offer["diff"]
            {
                return Err(conflict());
            }
            let attempt = learning::Attempt::begin(&store, &session_id, "review").await;
            let mut next = prefs.clone();
            next.shortcut = Some(prefs.reconcile(pattern.label).into());
            let result = commit(file, prefs, next).await;
            if result.is_ok() {
                *staged = None;
            }
            drop(editor);
            attempt
                .finish(
                    "confirm",
                    "shortcut.add",
                    None,
                    result.is_ok(),
                    if result.is_ok() {
                        "accepted"
                    } else {
                        "pending"
                    },
                )
                .await;
            result?;
            self.event_log
                .push(Event::new(
                    "shortcut.changed",
                    "bridled",
                    json!({"project_path":path,"session":session_id,"installed":true}),
                ))
                .await;
            return Ok(json!(true));
        }
        if method == "control.confirm" {
            return Err(conflict());
        }
        let api = api.read().await;
        let editor = view.read().await;
        // Even an empty layout after undo is a deliberate user choice.
        let available = renderer
            && api.is_some()
            && !editor.current.is_null()
            && editor.controls.layout() == &Layout::default();
        drop(editor);
        drop(api);
        let mut offer = report(&store, available, &prefs, pattern).await?;
        if has_shortcut_provider
            && let Ok(saved) = load::<Preferences>(&sidecar(&self.view_db, &path, "palette")?)
        {
            // A damaged shortcut must not prevent review of a different slot.
            let _ = saved.show_shortcut(&mut offer);
        }
        let Some(target) = params.get("target") else {
            return Ok(offer);
        };
        if offer["diff"].get("add").is_none() {
            return Ok(offer);
        }
        let mut editor = view.write().await;
        if *target != editor.current
            || target.is_null()
            || editor.controls.layout() != &Layout::default()
        {
            return Err(conflict());
        }
        let controls = &mut editor.controls;
        offer["target"] = target.clone();
        offer["base"] = json!(controls.layout().revision);
        offer["scope"] = json!("project view");
        stage(controls, offer)
    }
}
