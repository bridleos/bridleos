//! One managed presentation slot. Planning is untrusted; only the local
//! control channel may confirm an exact staged diff. No command dispatch
//! from a binding: the view interprets it through its existing preview path.
use super::*;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};

type Error = (i64, String);
fn conflict() -> Error {
    (
        -32000,
        "Control or view changed; request a new preview".into(),
    )
}
fn unavailable() -> Error {
    (-32000, "Private view storage unavailable or changed".into())
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Button {
    label: String,
    action: String,
    binding: String,
    pub theme: String,
}
impl Button {
    fn valid(&self) -> bool {
        self.action == view::PREVIEW
            && self.binding == "selection"
            && matches!(self.theme.as_str(), "dark" | "light")
            && valid_label(&self.label)
    }
}
fn valid_label(label: &str) -> bool {
    !label.trim().is_empty()
        && label.len() <= 40
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b' ')
}

#[derive(Default, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Layout {
    pub revision: u64,
    pub button: Option<Button>,
}

#[derive(Default, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    pub layout: Layout,
    previous: Option<Layout>,
}

// Use a host-owned sidecar, not a path in a checkout or browser storage
// under a recycled loopback origin. Include directory identity so replacing
// a checkout at the same path doesn't inherit the editor's state.
pub(super) fn sidecar(db: &Path, path: &Path, slot: &str) -> Result<PathBuf, Error> {
    let m = path.metadata().map_err(|_| unavailable())?;
    let digest = bridle_plugin::manifest::argv_digest(&[
        db.to_str().ok_or_else(unavailable)?.into(),
        path.to_str().ok_or_else(unavailable)?.into(),
        m.dev().to_string(),
        m.ino().to_string(),
        slot.into(),
    ]);
    let dir = db.with_added_extension("views");
    if let Err(e) = std::fs::DirBuilder::new().mode(0o700).create(&dir)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(unavailable());
    }
    let metadata = dir.symlink_metadata().map_err(|_| unavailable())?;
    if !metadata.is_dir()
        || metadata.mode() & 0o077 != 0
        || metadata.uid()
            != db
                .parent()
                .ok_or_else(unavailable)?
                .metadata()
                .map_err(|_| unavailable())?
                .uid()
    {
        return Err(unavailable());
    }
    Ok(dir.join(format!("{digest}.json")))
}

pub(super) fn load<T: Default + serde::de::DeserializeOwned>(file: &Path) -> Result<T, Error> {
    match file.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Ok(m)
            if m.is_file()
                && m.nlink() == 1
                && m.mode() & 0o077 == 0
                && m.len() <= 8 * 1024 * 1024 =>
        {
            ()
        }
        _ => return Err(unavailable()),
    }
    serde_json::from_slice(&std::fs::read(file).map_err(|_| unavailable())?)
        .map_err(|_| unavailable())
}

pub(super) fn save<T: Serialize + Default + serde::de::DeserializeOwned + PartialEq>(
    file: &Path,
    old: &T,
    next: &T,
) -> Result<(), Error> {
    let dir = file.parent().ok_or_else(unavailable)?;
    let guard = File::open(dir).map_err(|_| unavailable())?;
    guard.lock().map_err(|_| unavailable())?;
    if &load::<T>(file)? != old {
        return Err(conflict());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|_| unavailable())?;
    use std::io::Write;
    tmp.write_all(&serde_json::to_vec(next).map_err(|_| unavailable())?)
        .map_err(|_| unavailable())?;
    tmp.as_file().sync_all().map_err(|_| unavailable())?;
    tmp.persist(file).map_err(|_| unavailable())?;
    // Rename is the commit point. A durability warning cannot roll it back.
    if guard.sync_all().is_err() {
        warn!("view directory sync failed after commit");
    }
    Ok(())
}

pub(super) async fn commit<T>(path: PathBuf, old: T, next: T) -> Result<T, Error>
where
    T: Serialize + Default + serde::de::DeserializeOwned + PartialEq + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        save(&path, &old, &next)?;
        Ok(next)
    })
    .await
    .map_err(|_| unavailable())?
}

#[derive(Default)]
pub(super) struct Controls {
    pub snapshot: Snapshot,
    staged: Option<Value>,
}
impl Controls {
    pub fn read(file: &Path) -> Result<Self, Error> {
        let snapshot: Snapshot = load(file)?;
        if snapshot.layout.button.is_some() != snapshot.previous.is_some()
            || snapshot.layout.button.as_ref().is_some_and(|b| !b.valid())
            || snapshot.previous.as_ref().is_some_and(|p| {
                p.button.is_some() || p.revision.checked_add(1) != Some(snapshot.layout.revision)
            })
        {
            return Err(unavailable());
        }
        Ok(Self {
            snapshot,
            staged: None,
        })
    }
    pub fn layout(&self) -> &Layout {
        &self.snapshot.layout
    }
}

mod reflection;

impl Daemon {
    pub(super) async fn control(&self, method: &str, params: Value) -> Result<Value, Error> {
        if method == "control.confirm" && params["proposal"]["scope"] == "palette" {
            return self.reflect(method, params).await;
        }
        let path = canonical_project_path(&params)?;
        let (plugins, session, view, store, admin) = {
            let projects = self.projects.read().await;
            let p = projects.get(&path).ok_or_else(conflict)?;
            (
                p.plugins.clone(),
                p.session_id.clone(),
                p.view.clone(),
                p.store.clone(),
                p.learning_admin.clone(),
            )
        };
        if method == "control.decline" {
            let _guard = admin.lock().await;
            let attempt = learning::Attempt::begin(&store, &session, "review").await;
            let mut editor = view.write().await;
            let reviewed = editor.controls.staged.as_ref().ok_or_else(conflict)?;
            if Some(reviewed) != params.get("proposal") {
                return Err(conflict());
            }
            let palette = reviewed["scope"] == "palette";
            if reviewed["origin"] == "reflection" {
                reflection::update(
                    &sidecar(
                        &self.view_db,
                        &path,
                        if palette { "palette" } else { "suggestions" },
                    )?,
                    &json!({"declined":true}),
                    if palette {
                        learning::policy::PALETTE
                    } else {
                        learning::policy::VIEW
                    },
                )
                .await?;
            }
            let staged = editor.controls.staged.take().ok_or_else(conflict)?;
            let diff = &staged["diff"];
            let (action, change) = if palette {
                ("shortcut.add", "add")
            } else if diff.get("add").is_some() {
                ("control.add", "add")
            } else {
                ("control.undo", "remove")
            };
            drop(editor);
            attempt
                .finish(
                    "decline",
                    action,
                    learning::theme(&diff[change]["theme"]),
                    true,
                    "rejected",
                )
                .await;
            return Ok(json!(true));
        }
        let confirm = method == "control.confirm";
        let undo = params["undo"] == true;
        let target = if confirm {
            &params["proposal"]["target"]
        } else {
            &params["target"]
        };
        let base = {
            let editor = view.read().await;
            if target.is_null() || *target != editor.current {
                return Err(conflict());
            }
            editor.controls.snapshot.clone()
        };
        let candidate = if !confirm && !undo {
            let objective = require_str(&params, "objective")?;
            if objective.len() > 4096 {
                return Err((-32602, "Request too long".into()));
            }
            let result = plugins
                .call_service_command(
                    "adaptation.planner",
                    "adaptation.plan",
                    json!({
                        "objective":objective,"view":target["view"],"actions":target["actions"]
                    }),
                )
                .await
                .map_err(|_| (-32041, "Local planner unavailable".to_owned()))?;
            if result.is_null() {
                return Ok(Value::Null);
            }
            let button = serde_json::from_value::<Button>(result)
                .ok()
                .filter(Button::valid)
                .ok_or_else(|| (-32000, "Planner proposed unsupported control".to_owned()))?;
            Some(button)
        } else {
            None
        };
        let file = sidecar(&self.view_db, &path, "controls")?;
        // Removing a dead binding needs neither a planner nor a renderer.
        // The exact staged proposal is still checked below, even on undo.
        if candidate.is_some() || (confirm && params["proposal"]["diff"].get("add").is_some()) {
            view::check_actions(&plugins, true).await?;
        }
        let projects = self.projects.read().await;
        let p = projects
            .get(&path)
            .filter(|p| p.session_id == session)
            .ok_or_else(conflict)?;
        let api = p.api_surface.clone();
        drop(projects);
        let _guard = admin.lock().await;
        let gateway = api.read().await;
        let mut editor = view.write().await;
        if gateway.is_none()
            || *target != editor.current
            || editor.controls.snapshot != base
            || load::<Snapshot>(&file)? != base
        {
            return Err(conflict());
        }
        let controls = &mut editor.controls;
        if !confirm {
            if candidate == base.layout.button {
                return Ok(json!({"diff":{}}));
            }
            let diff = if undo && base.previous.is_some() {
                json!({"remove":base.layout.button})
            } else if !undo && base.layout.button.is_none() {
                json!({"add":candidate})
            } else {
                return Err((
                    -32000,
                    "A different control is installed; /undo first".into(),
                ));
            };
            let proposal = json!({"id":session::new_id(),"target":target,"base":base.layout.revision,
                "diff":diff,"scope":"project view","permissions":[]});
            controls.staged = Some(proposal.clone());
            return Ok(proposal);
        }
        let proposal = controls
            .staged
            .as_ref()
            .filter(|v| **v == params["proposal"] && v["base"] == base.layout.revision)
            .ok_or_else(conflict)?;
        if proposal["origin"] == "reflection" {
            let prefs = load(&sidecar(&self.view_db, &path, "suggestions")?)?;
            let report = reflection::report(&store, true, &prefs, learning::policy::VIEW).await?;
            if report["diff"] != proposal["diff"] || report["epoch"] != proposal["epoch"] {
                return Err(conflict());
            }
        }
        let mut next = if let Some(add) = proposal["diff"].get("add") {
            Snapshot {
                layout: Layout {
                    button: Some(serde_json::from_value(add.clone()).map_err(|_| conflict())?),
                    ..Layout::default()
                },
                previous: Some(base.layout.clone()),
            }
        } else {
            Snapshot {
                layout: base.previous.clone().ok_or_else(conflict)?,
                previous: None,
            }
        };
        next.layout.revision = base.layout.revision.checked_add(1).ok_or_else(conflict)?;
        let (action, change, revision, feedback) = if next.layout.button.is_some() {
            ("control.add", "add", next.layout.revision, "accepted")
        } else {
            ("control.undo", "remove", base.layout.revision, "undone")
        };
        let variant = learning::theme(&proposal["diff"][change]["theme"]);
        let attempt = learning::Attempt::begin(&store, &session, "review")
            .await
            .revision(revision);
        controls.snapshot = match commit(file, base, next).await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                attempt
                    .finish("confirm", action, variant, false, "pending")
                    .await;
                return Err(error);
            }
        };
        controls.staged = None;
        let layout = controls.layout().clone();
        // Preserve revision order for a concurrent undo.
        if change == "remove" && store.retract_approval("review", revision).await.is_err() {
            warn!("could not retract learning approval");
        }
        attempt
            .finish("confirm", action, variant, true, feedback)
            .await;
        drop(editor);
        drop(gateway);

        self.event_log
            .push(Event::new(
                "control.changed",
                "bridled",
                json!({"project_path":path,"session":session,"layout":layout}),
            ))
            .await;
        Ok(json!(layout))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    #[test]
    fn private_state_rejects_links_and_conflicts() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("global.db");
        File::create(&db).unwrap();
        let file = sidecar(&db, tmp.path(), "controls").unwrap();
        assert_ne!(file.parent(), db.parent());
        assert_eq!(file.parent().unwrap().metadata().unwrap().mode() & 0o077, 0);
        let old = Snapshot::default();
        let mut changed = old.clone();
        changed.layout.revision = 2;
        save(&file, &old, &changed).unwrap();
        assert_eq!(file.metadata().unwrap().mode() & 0o077, 0);
        assert!(save(&file, &old, &old).is_err());
        let link = file.with_extension("link");
        symlink(&file, &link).unwrap();
        assert!(load::<Snapshot>(&link).is_err());
        assert!(save(&link, &changed, &old).is_err());
        assert_eq!(load::<Snapshot>(&file).unwrap().layout.revision, 2);
    }
}
