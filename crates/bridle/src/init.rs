use crate::{
    catalog,
    planner::{Plan, Planner, ProjectProfile, Standard},
};
use bridle_core::{CapabilitySet, ConsequenceTier, PluginRole};
use bridle_plugin::{
    LOCKFILE_NAME, LockedPlugin, Lockfile, PLUGINS_DIR_NAME, PluginManifest, ProjectManifest,
    bundle_plugin_dir,
};
use bridle_rpc::call_daemon;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn markers(dir: &Path) -> Vec<&'static str> {
    let mut found = Vec::new();
    let has = |p: &Path, extensions: &[&str]| {
        p.read_dir().into_iter().flatten().flatten().any(|e| {
            e.file_type().is_ok_and(|t| t.is_file())
                && e.path()
                    .extension()
                    .and_then(|x| x.to_str())
                    .is_some_and(|ext| extensions.iter().any(|x| x.eq_ignore_ascii_case(ext)))
        })
    };
    let charts = dir.join("charts");
    if !charts.is_symlink() && has(&charts, &["txt"]) {
        found.push("charts/*.txt");
    }
    for name in [
        "project.godot",
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "go.mod",
    ] {
        if dir.join(name).is_file() {
            found.push(name);
        }
    }
    if has(dir, &["txt", "cho", "chordpro"]) {
        found.push("text files");
    }
    found
}

fn ask(prompt: &str) -> Result<String> {
    print!("{prompt}: ");
    io::stdout().flush()?;
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 {
        return Err("setup cancelled".into());
    }
    Ok(line.trim().to_ascii_lowercase())
}

pub struct Setup {
    pub profile: ProjectProfile,
    pub manifest: PathBuf,
    approval: Option<Proposal>,
}

#[derive(PartialEq)]
pub enum Mode {
    Init,
    Bare,
    FilesOnly,
}

struct Proposal {
    config: String,
    lock: Lockfile,
    grants: Vec<(String, CapabilitySet)>,
}

// Don't resolve project sources, materialize from a cache, or reconstruct
// consent from disk. Only this invocation's proposal may carry approval.
impl Proposal {
    fn stage(dir: &Path, name: &str, plan: &Plan, interactive: bool) -> Result<Self> {
        if name.chars().any(char::is_control) {
            return Err("invalid project name".into());
        }
        let mut config = format!("[project]\nname = {}\n", json!(name));
        if plan.web.is_none() {
            let surface = match plan.profile {
                ProjectProfile::Godot => "gui",
                ProjectProfile::WebApi => "tui",
                _ => "cli",
            };
            config.push_str(&format!("default_surface = \"{surface}\"\n"));
        }
        config.push_str(
            "\n[intelligence]\nmode = \"offline-first\"\nclassifier = \"local\"\nllm = \"local\"\n",
        );
        if let Some(goal) = plan.goal {
            config.push_str(&format!(
                "\n[intent]\nscope = \"project\"\nconfirmed = true\ngoal = {}\n",
                json!(goal)
            ));
        }
        if let Some(web) = plan.web {
            config.push_str(&format!(
                "\n[surface.web]\nui_plugin = {}\nbind = \"127.0.0.1:0\"\n",
                json!(web)
            ));
        }
        let mut lock = Lockfile {
            version: 1,
            plugins: vec![],
        };
        let mut grants = vec![];
        fs::create_dir_all(dir.join(".bridle/plugins"))?;
        for &id in plan.plugins {
            let path = dir.join(".bridle/plugins").join(id);
            catalog::extract(id, &path)?;
            let (plugin, _) = PluginManifest::load_from_dir(&path)?;
            if plugin.plugin.id != id {
                return Err("installed plugin ID mismatch".into());
            }
            let (_, sha256) = bundle_plugin_dir(&path)?;
            let source = format!("./.bridle/plugins/{id}");
            config.push_str(&format!(
                "\n[[plugins]]\nid = \"{id}\"\nsource = \"{source}\"\n"
            ));
            if plugin.plugin.role == PluginRole::Host {
                config.push_str("role = \"host\"\n");
            }
            let mut caps = plugin.effective_capabilities(None);
            if interactive {
                println!(
                    "{id} {} sha256:{sha256}\n  capabilities: {}; services: {}",
                    plugin.plugin.version,
                    json!(caps),
                    json!(plugin.runtime.provide)
                );
            }
            caps.retain(|c| c.tier() == ConsequenceTier::Tier2ApprovalRequired);
            if !caps.is_empty() {
                grants.push((id.to_owned(), caps));
            }
            lock.upsert(LockedPlugin {
                id: id.to_owned(),
                source,
                version: plugin.plugin.version,
                sha256,
            });
        }
        lock.save(dir.join(LOCKFILE_NAME))?;
        fs::write(dir.join(".bridle/bridle.toml"), &config)?;
        ProjectManifest::load_from_dir(dir)?;
        Ok(Self {
            config,
            lock,
            grants,
        })
    }

    fn check_mount(&self, mount: &Value) -> Result<()> {
        let rows = mount["plugins"]
            .as_array()
            .ok_or("missing mounted plugins")?;
        if rows.len() != self.lock.plugins.len() {
            return Err("unexpected plugin count".into());
        }
        for pin in &self.lock.plugins {
            let row = rows
                .iter()
                .find(|p| p["plugin_id"] == pin.id)
                .ok_or("missing plugin")?;
            if row["status"] == "active" {
                continue;
            }
            let pending = serde_json::from_value::<CapabilitySet>(row["pending"].clone())?;
            if row["status"] != "pending_approval"
                || !self
                    .grants
                    .iter()
                    .any(|(id, caps)| *id == pin.id && pending.is_subset(caps))
            {
                return Err(format!("unexpected approval request: {row}").into());
            }
        }
        Ok(())
    }

    fn verify(&self, dir: &Path) -> Result<()> {
        let lock = dir.join(LOCKFILE_NAME);
        let manifest = dir.join(".bridle/bridle.toml");
        if dir.join(PLUGINS_DIR_NAME).symlink_metadata().is_ok()
            || dir.join("bridle.toml").symlink_metadata().is_ok()
            || [
                ".bridle",
                ".bridle/plugins",
                ".bridle/bridle.toml",
                LOCKFILE_NAME,
            ]
            .iter()
            .any(|p| dir.join(p).is_symlink())
            || fs::read_to_string(manifest)? != self.config
            || Lockfile::load(lock)?.plugins != self.lock.plugins
        {
            return Err("setup changed; refusing approval".into());
        }
        for pin in &self.lock.plugins {
            let path = dir.join(&pin.source);
            if path.is_symlink() || bundle_plugin_dir(path)?.1 != pin.sha256 {
                return Err(format!("bundle changed: {}", pin.id).into());
            }
        }
        Ok(())
    }
}

impl Setup {
    pub async fn activate(self, socket: &Path, dir: &Path) -> Result<Option<Value>> {
        let Some(plan) = self.approval else {
            return Ok(None);
        };
        Self::mount(socket, dir, plan).await.map(Some).map_err(|e| format!(
            "{e}. Setup saved but activation incomplete. Inspect `bridleos mount` in the project and verify sources before `bridleos plugin approve ID CAPABILITY...` for pending plugins."
        ).into())
    }

    async fn mount(socket: &Path, dir: &Path, plan: Proposal) -> Result<Value> {
        plan.verify(dir)?;
        let mut mount = call_daemon(socket, "project.mount", json!({"path":dir})).await?;
        plan.check_mount(&mount)?;
        for (id, _) in &plan.grants {
            let row = mount["plugins"]
                .as_array_mut()
                .and_then(|a| a.iter_mut().find(|p| p["plugin_id"] == *id))
                .ok_or("missing plugin")?;
            if row["status"] == "active" {
                continue;
            }
            plan.verify(dir)?;
            *row = call_daemon(
                socket,
                "plugin.approve",
                json!({
                    "path":dir, "plugin_id":id, "capabilities":row["pending"],
                    "expected_sha256":plan.lock.get(id).unwrap().sha256,
                }),
            )
            .await?;
            if row["status"] != "active" {
                return Err(format!("failed to activate {id}: {row}").into());
            }
        }
        if mount["plugins"].as_array().is_none_or(|rows| {
            rows.len() != plan.lock.plugins.len() || rows.iter().any(|r| r["status"] != "active")
        }) {
            return Err("not all selected plugins are active".into());
        }
        Ok(mount)
    }
}

pub fn init_project_dir(
    dir: &Path,
    name: Option<&str>,
    profile: Option<&str>,
    mode: Mode,
) -> Result<Setup> {
    initialize(&Standard, dir, name, profile, mode)
}

fn initialize(
    planner: &dyn Planner,
    dir: &Path,
    name: Option<&str>,
    profile: Option<&str>,
    mode: Mode,
) -> Result<Setup> {
    let dir = dir.canonicalize()?;
    let markers = markers(&dir);
    let detected = match profile {
        Some(raw) => ProjectProfile::from_override(raw).ok_or_else(|| {
            format!("unknown profile '{raw}' (expected: music, web-api, godot, blank)")
        })?,
        None => planner.infer(&markers),
    };
    if let Some(manifest) = ProjectManifest::find_in_dir(&dir) {
        return Ok(Setup {
            profile: detected,
            manifest,
            approval: None,
        });
    }
    let interactive = io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && profile.is_none()
        && mode != Mode::FilesOnly;
    let answer = if interactive && let Some(question) = planner.question(&markers) {
        println!("Found {} in {:?}.", markers.join(", "), dir);
        Some(ask(question)?)
    } else if mode == Mode::Bare {
        return Err("no project manifest; use `bridleos init` to create one".into());
    } else {
        None
    };
    let plan = planner
        .propose(detected, answer.as_deref())
        .ok_or("unknown goal; setup cancelled")?;
    let name = name
        .or_else(|| dir.file_name()?.to_str())
        .unwrap_or("bridle-project");
    let plugins = !plan.plugins.is_empty();
    let preflight = || -> Result<()> {
        if dir.join(".bridle").is_symlink() {
            return Err("setup conflict: .bridle is a symlink".into());
        }
        let mut paths = vec!["bridle.toml", ".bridle/bridle.toml"];
        if plugins {
            paths.extend([LOCKFILE_NAME, PLUGINS_DIR_NAME, ".bridle/plugins"]);
        }
        for p in paths {
            match dir.join(p).symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
                Ok(_) => return Err(format!("setup conflict: refusing to overwrite {p}; inspect and move conflicting files aside before retrying").into()),
            }
        }
        Ok(())
    };
    preflight()?;
    let approval = if answer.is_some() && plugins {
        // Discard scratch files before waiting for input (including Ctrl-C).
        let proposal = Proposal::stage(tempfile::tempdir()?.path(), name, &plan, true)?;
        println!(
            "Confirm project goal '{}'. These exact bundled plugins run unsandboxed as you. Local loopback only; external disclosure requires separate consent.",
            plan.goal.unwrap()
        );
        if ask("Approve these bundles and save setup? [yes/no]")? != "yes" {
            return Err("setup cancelled; nothing approved".into());
        }
        preflight()?;
        Some(proposal)
    } else {
        None
    };
    let stage = tempfile::tempdir_in(&dir)?;
    let staged = Proposal::stage(stage.path(), name, &plan, false)?;
    approval.as_ref().unwrap_or(&staged).verify(stage.path())?;
    let target = dir.join(".bridle");
    let manifest = target.join("bridle.toml");
    preflight()?;
    publish(stage.path(), &dir, plugins)?;
    Ok(Setup {
        profile: plan.profile,
        manifest,
        approval,
    })
}

fn publish(stage: &Path, dir: &Path, plugins: bool) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let target = dir.join(".bridle");
    fs::create_dir_all(&target)?;
    let commit = || {
        fs::hard_link(
            stage.join(".bridle/bridle.toml"),
            target.join("bridle.toml"),
        )
    };
    if !plugins {
        return commit();
    }

    // Publish the manifest last. Only roll back objects we actually installed.
    let identity = |path: &Path| path.symlink_metadata().map(|m| (m.dev(), m.ino()));
    let lock = dir.join(LOCKFILE_NAME);
    let src = stage.join(".bridle/plugins");
    let dest = target.join("plugins");
    let bundle_id = identity(&src)?;
    let lock_id = identity(&stage.join(LOCKFILE_NAME))?;
    fs::hard_link(stage.join(LOCKFILE_NAME), &lock)?;
    let result = fs::rename(&src, &dest).and_then(|_| commit());
    if result.is_err() {
        if identity(&dest).ok() == Some(bundle_id) {
            let _ = fs::rename(dest, src);
        }
        if identity(&lock).ok() == Some(lock_id) {
            let _ = fs::remove_file(lock);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn approval_does_not_cover_other_capabilities_or_substituted_ids() {
        let tmp = tempdir().unwrap();
        let plan = Standard
            .propose(ProjectProfile::Music, Some("edit"))
            .unwrap();
        let reviewed = Proposal::stage(tmp.path(), "demo", &plan, false).unwrap();
        let mut mount = json!({"plugins": [
            {"plugin_id":"song-to-html","status":"pending_approval","pending":["process.spawn"]},
            {"plugin_id":"songbook-web","status":"active"},
            {"plugin_id":"api-http-ws","status":"pending_approval","pending":["service.provide.host","process.spawn"]}
        ]});
        reviewed.check_mount(&mount).unwrap();
        mount["plugins"][2]["pending"] = json!(["fs.write"]);
        assert!(reviewed.check_mount(&mount).is_err());
        mount["plugins"][2]["pending"] = json!(["process.spawn"]);
        mount["plugins"][2]["plugin_id"] = json!("substitute");
        assert!(reviewed.check_mount(&mount).is_err());
    }

    #[test]
    fn publication_conflict_preserves_winner_without_orphaning_our_pins() {
        let tmp = tempdir().unwrap();
        let stage = tempfile::tempdir_in(tmp.path()).unwrap();
        let plan = Standard
            .propose(ProjectProfile::Music, Some("edit"))
            .unwrap();
        Proposal::stage(stage.path(), "demo", &plan, false).unwrap();
        fs::create_dir(tmp.path().join(".bridle")).unwrap();
        let winner = tmp.path().join(".bridle/bridle.toml");
        fs::write(&winner, "winner").unwrap();
        assert!(publish(stage.path(), tmp.path(), true).is_err());
        assert_eq!(fs::read_to_string(winner).unwrap(), "winner");
        assert!(!tmp.path().join(LOCKFILE_NAME).exists());
        assert!(!tmp.path().join(".bridle/plugins").exists());
    }

    #[test]
    fn a_project_cannot_replace_reviewed_bytes_or_supply_its_own_pins() {
        let tmp = tempdir().unwrap();
        let plan = Standard
            .propose(ProjectProfile::Music, Some("stage"))
            .unwrap();
        let reviewed = Proposal::stage(tmp.path(), "demo", &plan, false).unwrap();
        reviewed.verify(tmp.path()).unwrap();
        let plugin = tmp.path().join(".bridle/plugins/song-to-html");
        fs::write(plugin.join("main.py"), "print('substitute')").unwrap();
        assert!(reviewed.verify(tmp.path()).is_err());
        let mut replaced = reviewed.lock.clone();
        let mut pin = replaced.get("song-to-html").unwrap().clone();
        pin.sha256 = bundle_plugin_dir(plugin).unwrap().1;
        replaced.upsert(pin);
        replaced.save(tmp.path().join(LOCKFILE_NAME)).unwrap();
        assert!(reviewed.verify(tmp.path()).is_err());
    }

    #[test]
    fn detects_godot_web_music_and_blank_profiles() {
        let tmp = tempdir().unwrap();
        let detect = || Standard.infer(&markers(tmp.path()));
        assert_eq!(detect(), ProjectProfile::Blank);
        fs::write(tmp.path().join("README.md"), "not a songbook").unwrap();
        assert_eq!(detect(), ProjectProfile::Blank);
        fs::write(tmp.path().join("song.txt"), "[C]hello").unwrap();
        assert_eq!(detect(), ProjectProfile::Music);
        fs::write(tmp.path().join("Cargo.toml"), "[package]").unwrap();
        assert_eq!(detect(), ProjectProfile::WebApi);
        fs::write(tmp.path().join("project.godot"), "").unwrap();
        assert_eq!(detect(), ProjectProfile::Godot);
    }

    #[test]
    fn bundled_stage_files_match_distribution_sources() {
        let tmp = tempdir().unwrap();
        let plan = Standard
            .propose(ProjectProfile::Music, Some("stage"))
            .unwrap();
        let proposal = Proposal::stage(tmp.path(), "demo", &plan, false).unwrap();
        for pin in proposal.lock.plugins {
            let source = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../plugins")
                .join(&pin.id);
            assert_eq!(
                bundle_plugin_dir(source).unwrap().1,
                pin.sha256,
                "{}",
                pin.id
            );
        }
    }

    #[test]
    fn init_creates_manifest_and_music_starter_plugin() {
        let tmp = tempdir().unwrap();
        fs::write(tmp.path().join("demo.txt"), "[G]Hello").unwrap();
        let setup = init_project_dir(tmp.path(), Some("band"), None, Mode::FilesOnly).unwrap();
        assert_eq!(setup.profile, ProjectProfile::Music);
        assert!(setup.manifest.exists());
        assert!(
            tmp.path()
                .join(".bridle/plugins/song-to-html/plugin.toml")
                .exists()
        );
    }
}
