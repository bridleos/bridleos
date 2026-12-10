use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bridle_core::{Capability, CapabilitySet};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::Result;

/// Project-level manifest (`.bridle/bridle.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectManifest {
    pub project: ProjectMeta,
    #[serde(default)]
    pub intelligence: IntelligenceConfig,
    #[serde(default)]
    pub plugins: Vec<ProjectPluginRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMeta {
    pub name: String,
    #[serde(default = "default_surface")]
    pub default_surface: String,
}

fn default_surface() -> String {
    "cli".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntelligenceConfig {
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default = "default_local")]
    pub classifier: String,
    #[serde(default = "default_local")]
    pub llm: String,
}

impl Default for IntelligenceConfig {
    fn default() -> Self {
        Self {
            mode: default_mode(),
            classifier: default_local(),
            llm: default_local(),
        }
    }
}

fn default_mode() -> String {
    "offline-first".into()
}

fn default_local() -> String {
    "local".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectPluginRef {
    pub id: String,
    pub source: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

/// Plugin-level manifest (`plugin.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub plugin: PluginMeta,
    pub runtime: RuntimeConfig,
    #[serde(default)]
    pub capabilities: CapabilitiesConfig,
    #[serde(default)]
    pub commands: Vec<CommandSpec>,
    #[serde(default)]
    pub views: Vec<ViewSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginMeta {
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeKind {
    RpcStdio,
    McpStdio,
    Wasm,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeConfig {
    pub kind: RuntimeKind,
    pub entrypoint: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub inject: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CapabilitiesConfig {
    #[serde(default)]
    pub allow: Vec<Capability>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewSpec {
    pub name: String,
    pub kind: String,
}

impl PluginManifest {
    pub fn parse_str(content: &str) -> Result<Self> {
        Ok(toml::from_str(content)?)
    }

    pub fn load_from_dir(dir: impl AsRef<Path>) -> Result<(Self, String)> {
        let path = dir.as_ref().join("plugin.toml");
        let raw = std::fs::read_to_string(&path)?;
        let manifest = Self::parse_str(&raw)?;
        Ok((manifest, raw))
    }

    pub fn capability_set(&self) -> CapabilitySet {
        self.capabilities.allow.iter().cloned().collect()
    }
}

/// Captures all UTF-8 files in a plugin directory and computes a deterministic SHA-256 hash.
pub fn bundle_plugin_dir(dir: impl AsRef<Path>) -> Result<(BTreeMap<String, String>, String)> {
    let root = dir.as_ref();
    let mut files = BTreeMap::new();
    collect_files(root, root, &mut files)?;

    let mut hasher = Sha256::new();
    for (rel, content) in &files {
        hasher.update(rel.as_bytes());
        hasher.update([0u8]);
        hasher.update(content.as_bytes());
        hasher.update([0u8]);
    }
    let hash = format!("{:x}", hasher.finalize());
    Ok((files, hash))
}

fn collect_files(root: &Path, current: &Path, out: &mut BTreeMap<String, String>) -> Result<()> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(current)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();

    for path in entries {
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') || name == "__pycache__" || name == "target" {
                continue;
            }
            collect_files(root, &path, out)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if let Ok(content) = std::fs::read_to_string(&path) {
                out.insert(rel, content);
            }
        }
    }
    Ok(())
}

/// Restores a snapshot's files into `dir`, ensuring parent directories exist.
pub fn restore_plugin_files(dir: impl AsRef<Path>, files: &BTreeMap<String, String>) -> Result<()> {
    let root = dir.as_ref();
    std::fs::create_dir_all(root)?;
    for (rel, content) in files {
        let dest = root.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, content)?;
    }
    Ok(())
}
