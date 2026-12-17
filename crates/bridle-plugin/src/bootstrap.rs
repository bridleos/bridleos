//! `cwd` app bootstrap: plugin source resolution, cache, `bridle.lock` verification,
//! and materialization into `./bridle_plugins/`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::error::{PluginError, Result};
use crate::manifest::{
    PluginManifest, ProjectManifest, ProjectPluginRef, bundle_plugin_dir, restore_plugin_files,
    validate_plugin_id,
};

pub const PLUGINS_DIR_NAME: &str = "bridle_plugins";
pub const LOCKFILE_NAME: &str = "bridle.lock";

/// Pinned plugin digest entry in `bridle.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedPlugin {
    pub id: String,
    pub source: String,
    pub version: String,
    pub sha256: String,
}

/// Reproducible lockfile (`bridle.lock`) written beside `bridle.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Lockfile {
    #[serde(default = "default_lock_version")]
    pub version: u32,
    #[serde(default)]
    pub plugins: Vec<LockedPlugin>,
}

fn default_lock_version() -> u32 {
    1
}

impl Lockfile {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        Ok(toml::from_str(&raw)?)
    }

    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let raw = toml::to_string_pretty(self).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string())
        })?;
        std::fs::write(path, raw)?;
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&LockedPlugin> {
        self.plugins.iter().find(|p| p.id == id)
    }

    pub fn upsert(&mut self, entry: LockedPlugin) {
        if let Some(existing) = self.plugins.iter_mut().find(|p| p.id == entry.id) {
            *existing = entry;
        } else {
            self.plugins.push(entry);
            self.plugins.sort_by(|a, b| a.id.cmp(&b.id));
        }
    }
}

/// Options controlling `materialize_plugins`.
#[derive(Debug, Clone, Default)]
pub struct BootstrapOptions {
    /// Override global plugin cache dir (defaults to `$XDG_CACHE_HOME/bridle/plugins`).
    pub cache_dir: Option<PathBuf>,
    /// Optional base directory for resolving `builtin:<id>` plugin sources.
    pub builtin_dir: Option<PathBuf>,
    /// When `true`, re-compute and update `bridle.lock` hashes if sources changed.
    pub update_lock: bool,
}

/// Summary of one materialized plugin inside `./bridle_plugins/<id>/`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaterializedPlugin {
    pub id: String,
    pub version: String,
    pub source: String,
    pub sha256: String,
    pub dest_dir: String,
    pub from_cache: bool,
}

/// Full report returned by `materialize_plugins`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootstrapReport {
    pub project_name: String,
    pub manifest_path: String,
    pub lockfile_path: String,
    pub plugins_dir: String,
    pub materialized: Vec<MaterializedPlugin>,
}

/// Default global cache directory: `$XDG_CACHE_HOME/bridle/plugins` or `$HOME/.cache/bridle/plugins`.
pub fn default_plugin_cache_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("bridle/plugins");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".cache/bridle/plugins")
}

/// Copy an app template's `bridle.toml` (and optional `bridle.lock`) into `target_cwd`
/// if `target_cwd` does not already have a manifest.
///
/// Relative local plugin paths inside the template's `bridle.toml` are rewritten to
/// absolute paths so they continue to resolve from `target_cwd`.
pub fn bootstrap_app_template(app_template_dir: &Path, target_cwd: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(target_cwd)?;
    if let Some(existing) = ProjectManifest::find_in_dir(target_cwd) {
        return Ok(existing);
    }

    let (mut manifest, src_manifest_path) = ProjectManifest::load_from_dir(app_template_dir)?;
    let template_base = std::fs::canonicalize(app_template_dir)
        .unwrap_or_else(|_| app_template_dir.to_path_buf());

    for pref in &mut manifest.plugins {
        if is_relative_local_source(&pref.source) {
            let abs = template_base.join(&pref.source);
            let canonical = std::fs::canonicalize(&abs).unwrap_or(abs);
            pref.source = canonical.display().to_string();
        }
    }

    let dest_manifest = target_cwd.join("bridle.toml");
    let raw = toml::to_string_pretty(&manifest).map_err(|e| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string())
    })?;
    std::fs::write(&dest_manifest, raw)?;

    if let Some(parent) = src_manifest_path.parent() {
        let src_lock = parent.join(LOCKFILE_NAME);
        if src_lock.is_file() {
            let _ = std::fs::copy(src_lock, target_cwd.join(LOCKFILE_NAME));
        }
    }

    Ok(dest_manifest)
}

/// Resolve all enabled plugins declared in `bridle.toml` (or `.bridle/bridle.toml`),
/// cache them under `cache_dir`, verify/update `bridle.lock`, and materialize them into
/// `<cwd>/bridle_plugins/<id>/`.
pub fn materialize_plugins(
    project_dir: impl AsRef<Path>,
    opts: &BootstrapOptions,
) -> Result<BootstrapReport> {
    let project_dir = project_dir.as_ref();
    let (manifest, manifest_path) = ProjectManifest::load_from_dir(project_dir)?;
    let lockfile_path = project_dir.join(LOCKFILE_NAME);
    let mut lockfile = if lockfile_path.is_file() {
        Lockfile::load(&lockfile_path)?
    } else {
        Lockfile {
            version: 1,
            plugins: Vec::new(),
        }
    };

    let cache_dir = opts
        .cache_dir
        .clone()
        .unwrap_or_else(default_plugin_cache_dir);
    std::fs::create_dir_all(&cache_dir)?;

    let canonical_project = std::fs::canonicalize(project_dir)?;
    let plugins_dir = project_dir.join(PLUGINS_DIR_NAME);
    if let Ok(meta) = std::fs::symlink_metadata(&plugins_dir)
        && meta.file_type().is_symlink()
    {
        return Err(PluginError::PathEscape(format!(
            "refusing symlinked plugins directory: {}",
            plugins_dir.display()
        )));
    }
    std::fs::create_dir_all(&plugins_dir)?;
    let canonical_plugins_dir = std::fs::canonicalize(&plugins_dir)?;
    if !canonical_plugins_dir.starts_with(&canonical_project) {
        return Err(PluginError::PathEscape(format!(
            "plugins directory '{}' escapes project root '{}'",
            canonical_plugins_dir.display(),
            canonical_project.display()
        )));
    }

    let mut seen_ids = HashSet::new();
    let mut materialized = Vec::new();
    for pref in manifest.plugins.iter().filter(|p| p.enabled) {
        validate_plugin_id(&pref.id)?;
        if !seen_ids.insert(pref.id.clone()) {
            return Err(PluginError::InvalidManifest {
                plugin_id: pref.id.clone(),
                reason: "duplicate plugin id in bridle.toml".into(),
            });
        }
        let item = materialize_one(
            project_dir,
            &plugins_dir,
            &cache_dir,
            opts.builtin_dir.as_deref(),
            pref,
            &mut lockfile,
            opts.update_lock,
        )?;
        materialized.push(item);
    }

    lockfile.save(&lockfile_path)?;

    Ok(BootstrapReport {
        project_name: manifest.display_name().to_string(),
        manifest_path: manifest_path.display().to_string(),
        lockfile_path: lockfile_path.display().to_string(),
        plugins_dir: plugins_dir.display().to_string(),
        materialized,
    })
}

fn materialize_one(
    project_dir: &Path,
    plugins_dir: &Path,
    cache_dir: &Path,
    builtin_dir: Option<&Path>,
    pref: &ProjectPluginRef,
    lockfile: &mut Lockfile,
    update_lock: bool,
) -> Result<MaterializedPlugin> {
    let dest_dir = plugins_dir.join(&pref.id);
    let locked = lockfile.get(&pref.id).cloned();
    let is_remote = pref.source.starts_with("git+");

    // Fast path for remote sources only: if locked for this exact source and present in cache,
    // materialize offline directly from the global cache. Local sources are always rehashed
    // so local edits are never silently ignored.
    if is_remote
        && !update_lock
        && let Some(ref entry) = locked
        && entry.source == pref.source
    {
        let cached_path = cache_dir.join(&pref.id).join(&entry.sha256);
        if cached_path.is_dir() {
            let (files, actual_hash) = bundle_plugin_dir(&cached_path)?;
            if actual_hash == entry.sha256 {
                replace_dir_atomically(&dest_dir, &files)?;
                return Ok(MaterializedPlugin {
                    id: pref.id.clone(),
                    version: entry.version.clone(),
                    source: pref.source.clone(),
                    sha256: entry.sha256.clone(),
                    dest_dir: dest_dir.display().to_string(),
                    from_cache: true,
                });
            }
        }
    }

    // Resolve source into a local directory (local path, builtin, or git clone into tempdir).
    let (source_dir, _temp_guard) = resolve_source_dir(project_dir, builtin_dir, pref)?;
    if let (Ok(c_src), Ok(c_dst)) = (
        std::fs::canonicalize(&source_dir),
        std::fs::canonicalize(&dest_dir),
    ) && c_src == c_dst
    {
        return Err(PluginError::SourceError {
            plugin_id: pref.id.clone(),
            message: "plugin source directory cannot be the same as ./bridle_plugins/<id>".into(),
        });
    }

    let (plugin_manifest, _) = PluginManifest::load_from_dir(&source_dir)?;
    if plugin_manifest.plugin.id != pref.id {
        return Err(PluginError::InvalidManifest {
            plugin_id: pref.id.clone(),
            reason: format!(
                "manifest plugin.id '{}' does not match bridle.toml id '{}'",
                plugin_manifest.plugin.id, pref.id
            ),
        });
    }
    let (files, sha256) = bundle_plugin_dir(&source_dir)?;

    // Verify lockfile digest unless `--update-lock` was passed.
    if !update_lock
        && let Some(ref entry) = locked
        && entry.source == pref.source
        && entry.sha256 != sha256
    {
        return Err(PluginError::LockfileMismatch {
            plugin_id: pref.id.clone(),
            expected: entry.sha256.clone(),
            actual: sha256,
        });
    }

    // Populate (or heal) global cache `<cache>/<id>/<sha256>/`.
    let cached_path = cache_dir.join(&pref.id).join(&sha256);
    let from_cache = if cached_path.is_dir() {
        bundle_plugin_dir(&cached_path).is_ok_and(|(_, h)| h == sha256)
    } else {
        false
    };
    if !from_cache {
        replace_dir_atomically(&cached_path, &files)?;
    }

    // Materialize into `<cwd>/bridle_plugins/<id>/` atomically.
    replace_dir_atomically(&dest_dir, &files)?;

    lockfile.upsert(LockedPlugin {
        id: pref.id.clone(),
        source: pref.source.clone(),
        version: plugin_manifest.plugin.version.clone(),
        sha256: sha256.clone(),
    });

    Ok(MaterializedPlugin {
        id: pref.id.clone(),
        version: plugin_manifest.plugin.version,
        source: pref.source.clone(),
        sha256,
        dest_dir: dest_dir.display().to_string(),
        from_cache,
    })
}

fn replace_dir_atomically(dest_dir: &Path, files: &BTreeMap<String, String>) -> Result<()> {
    let parent = dest_dir.parent().ok_or_else(|| {
        PluginError::PathEscape(format!("invalid destination directory: {}", dest_dir.display()))
    })?;
    if let Ok(meta) = std::fs::symlink_metadata(dest_dir)
        && meta.file_type().is_symlink()
    {
        return Err(PluginError::PathEscape(format!(
            "refusing symlinked plugin destination: {}",
            dest_dir.display()
        )));
    }
    std::fs::create_dir_all(parent)?;
    let stage = tempfile::Builder::new()
        .prefix(".bridle-stage-")
        .tempdir_in(parent)?;
    restore_plugin_files(stage.path(), files)?;
    let staged_path = stage.keep();
    if dest_dir.exists() {
        std::fs::remove_dir_all(dest_dir)?;
    }
    std::fs::rename(&staged_path, dest_dir)?;
    Ok(())
}

fn is_relative_local_source(source: &str) -> bool {
    !source.starts_with('/')
        && !source.starts_with("builtin:")
        && !source.starts_with("git+")
}

fn resolve_source_dir(
    project_dir: &Path,
    builtin_dir: Option<&Path>,
    pref: &ProjectPluginRef,
) -> Result<(PathBuf, Option<tempfile::TempDir>)> {
    if let Some(builtin_id) = pref.source.strip_prefix("builtin:") {
        if let Some(base) = builtin_dir {
            let candidate = base.join(builtin_id);
            if candidate.is_dir() {
                return Ok((candidate, None));
            }
        }
        if let Ok(env_dir) = std::env::var("BRIDLE_BUILTIN_PLUGINS_DIR") {
            let candidate = PathBuf::from(env_dir).join(builtin_id);
            if candidate.is_dir() {
                return Ok((candidate, None));
            }
        }
        return Err(PluginError::SourceError {
            plugin_id: pref.id.clone(),
            message: format!(
                "builtin plugin '{builtin_id}' not found (set BRIDLE_BUILTIN_PLUGINS_DIR)"
            ),
        });
    }

    if let Some(git_spec) = pref.source.strip_prefix("git+") {
        let (repo_url, git_ref) = match git_spec.split_once('#') {
            Some((u, r)) => (u, Some(r)),
            None => (git_spec, None),
        };
        let tmp = tempfile::tempdir()?;
        let mut cmd = Command::new("git");
        cmd.arg("clone").arg("--depth").arg("1");
        if let Some(r) = git_ref {
            cmd.arg("--branch").arg(r);
        }
        let status = cmd
            .arg("--")
            .arg(repo_url)
            .arg(tmp.path())
            .status()
            .map_err(|e| PluginError::SourceError {
                plugin_id: pref.id.clone(),
                message: format!("failed to invoke git clone: {e}"),
            })?;
        if !status.success() {
            return Err(PluginError::SourceError {
                plugin_id: pref.id.clone(),
                message: format!("git clone failed for '{repo_url}' (exit {status})"),
            });
        }
        let path = tmp.path().to_path_buf();
        return Ok((path, Some(tmp)));
    }

    let local = if pref.source.starts_with('/') {
        PathBuf::from(&pref.source)
    } else {
        project_dir.join(&pref.source)
    };
    if !local.is_dir() {
        return Err(PluginError::SourceError {
            plugin_id: pref.id.clone(),
            message: format!("local plugin directory not found: {}", local.display()),
        });
    }
    Ok((local, None))
}
