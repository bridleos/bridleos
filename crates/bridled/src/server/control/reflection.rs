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

#[derive(Serialize, Deserialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Preferences {
    baseline: Option<String>,
    label: Option<String>,
    label_pinned: bool,
    pinned: bool,
    declined: bool,
    quiet_until: u64,
}

impl Preferences {
    fn reconcile<'a>(&'a self, next: &'a str) -> &'a str {
        match self.label.as_deref() {
            Some(current) if self.label_pinned || Some(current) != self.baseline.as_deref() => {
                current
            }
            _ => next,
        }
    }
}

pub(super) async fn update(file: &Path, patch: &Value) -> Result<Value, Error> {
    let old: Preferences = load(file)?;
    let mut value = json!(old);
    let invalid = || (-32602, "Invalid suggestion preference".into());
    for (key, v) in patch.as_object().ok_or_else(invalid)? {
        if key == "baseline" {
            return Err(invalid());
        }
        value[key] = v.clone();
    }
    let mut next: Preferences = serde_json::from_value(value).map_err(|_| invalid())?;
    if next.label.as_deref().is_some_and(|l| !valid_label(l)) {
        return Err(invalid());
    }
    if patch.get("label").is_some() {
        next.baseline = next.label.as_ref().map(|_| policy::LABEL.into());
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
    let mut offer = policy::reflect(&rows, available, prefs.reconcile(policy::LABEL));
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
        let button: Button = serde_json::from_value(add.clone()).map_err(|_| conflict())?;
        if !button.valid() {
            return Err(conflict());
        }
        *add = json!(button);
    }
    Ok(offer)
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
        drop(projects);
        let _guard = admin.lock().await;
        let file = sidecar(&self.view_db, &path, "suggestions")?;
        if method == "learning.preferences" {
            return update(&file, &params["patch"]).await;
        }
        let prefs = load(&file)?;
        let renderer = view::check_actions(&plugins, true).await.is_ok();
        let api = api.read().await;
        let editor = view.read().await;
        // Even an empty layout after undo is a deliberate user choice.
        let available = renderer
            && api.is_some()
            && !editor.current.is_null()
            && editor.controls.layout() == &Layout::default();
        drop(editor);
        drop(api);
        let mut offer = report(&store, available, &prefs).await?;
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
        offer["origin"] = json!("reflection");
        offer["target"] = target.clone();
        offer["base"] = json!(controls.layout().revision);
        offer["scope"] = json!("project view");
        offer["permissions"] = json!([]);
        if let Some(previous) = &controls.staged {
            if previous["origin"] != "reflection" && previous["target"] == *target {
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
}
