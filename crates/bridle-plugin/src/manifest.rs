use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bridle_core::{Capability, CapabilitySet, PluginRole, is_privileged_host_service};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

const BINARY_SNAPSHOT_PREFIX: &str = "__bridle_base64__:";

use crate::error::Result;

/// Project- or App-level manifest (`./bridle.toml` or `.bridle/bridle.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectManifest {
    #[serde(default)]
    pub project: Option<ProjectMeta>,
    #[serde(default)]
    pub app: Option<AppMeta>,
    #[serde(default)]
    pub policy: PolicyConfig,
    #[serde(default)]
    pub surface: SurfaceConfig,
    #[serde(default)]
    pub intelligence: IntelligenceConfig,
    #[serde(default)]
    pub plugins: Vec<ProjectPluginRef>,
}

impl ProjectManifest {
    /// Locate `./bridle.toml` (preferred) or `.bridle/bridle.toml` (legacy Phase 1) inside `dir`.
    pub fn find_in_dir(dir: impl AsRef<Path>) -> Option<PathBuf> {
        let root = dir.as_ref();
        let top = root.join("bridle.toml");
        if top.is_file() {
            return Some(top);
        }
        let nested = root.join(".bridle/bridle.toml");
        if nested.is_file() {
            return Some(nested);
        }
        None
    }

    /// Load `./bridle.toml` or `.bridle/bridle.toml` from `dir`.
    pub fn load_from_dir(dir: impl AsRef<Path>) -> Result<(Self, PathBuf)> {
        let path = Self::find_in_dir(dir.as_ref()).ok_or_else(|| {
            crate::error::PluginError::NotFound(format!(
                "bridle.toml or .bridle/bridle.toml in {}",
                dir.as_ref().display()
            ))
        })?;
        let raw = std::fs::read_to_string(&path)?;
        let manifest: Self = toml::from_str(&raw)?;
        Ok((manifest, path))
    }

    /// Canonical project/app name from `[app]` or `[project]`.
    pub fn display_name(&self) -> &str {
        if let Some(app) = &self.app {
            &app.name
        } else if let Some(proj) = &self.project {
            &proj.name
        } else {
            "unnamed"
        }
    }

    /// Configured default surface (`cli`, `tui`, `web`, `gui`).
    pub fn default_surface(&self) -> &str {
        if let Some(app) = &self.app {
            &app.default_surface
        } else if let Some(proj) = &self.project {
            &proj.default_surface
        } else {
            "cli"
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppMeta {
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default = "default_surface")]
    pub default_surface: String,
}

fn default_version() -> String {
    "0.1.0".into()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PolicyConfig {
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub require_services: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SurfaceConfig {
    #[serde(default)]
    pub web: Option<WebSurfaceConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebSurfaceConfig {
    #[serde(default = "default_api_service")]
    pub service: String,
    #[serde(default)]
    pub ui_plugin: Option<String>,
    #[serde(default = "default_loopback_bind")]
    pub bind: String,
    #[serde(default)]
    pub open_browser: bool,
}

fn default_api_service() -> String {
    "api.service".into()
}

fn default_loopback_bind() -> String {
    "127.0.0.1:0".into()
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
    #[serde(default)]
    pub role: PluginRole,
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
    #[serde(default)]
    pub role: PluginRole,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeKind {
    RpcStdio,
    McpStdio,
    Wasm,
    StaticAssets,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeConfig {
    pub kind: RuntimeKind,
    #[serde(default)]
    pub entrypoint: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub assets_dir: Option<String>,
    #[serde(default)]
    pub inject: Vec<String>,
    #[serde(default)]
    pub provide: Vec<String>,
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
    #[serde(default)]
    pub input_schema: Option<Value>,
    #[serde(default)]
    pub output_schema: Option<Value>,
    #[serde(default)]
    pub required_capabilities: Vec<Capability>,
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

    /// Resolve the effective role for this plugin, allowing a project manifest override
    /// to promote a plugin to `PluginRole::Host`.
    pub fn effective_role(&self, role_override: Option<PluginRole>) -> PluginRole {
        match role_override {
            Some(PluginRole::Host) => PluginRole::Host,
            _ => self.plugin.role,
        }
    }

    /// Returns `true` if this manifest declares any privileged host service in `runtime.provide`.
    pub fn provides_privileged_service(&self) -> bool {
        self.runtime
            .provide
            .iter()
            .any(|s| is_privileged_host_service(s))
    }

    /// Full capability set enforced by `PolicyGate`, automatically including
    /// `Capability::ServiceProvideHost` for host plugins or privileged service providers,
    /// plus any per-command `required_capabilities`.
    pub fn effective_capabilities(&self, role_override: Option<PluginRole>) -> CapabilitySet {
        let mut caps = self.capability_set();
        if self.effective_role(role_override) == PluginRole::Host
            || self.provides_privileged_service()
        {
            caps.insert(Capability::ServiceProvideHost);
        }
        for cmd in &self.commands {
            for cap in &cmd.required_capabilities {
                caps.insert(cap.clone());
            }
        }
        caps
    }
}

/// Captures all files (UTF-8 text and binary assets) in a plugin directory and computes
/// a deterministic SHA-256 hash over raw file bytes.
pub fn bundle_plugin_dir(dir: impl AsRef<Path>) -> Result<(BTreeMap<String, String>, String)> {
    let root = dir.as_ref();
    let mut raw_files = BTreeMap::new();
    collect_files(root, root, &mut raw_files)?;

    let mut hasher = Sha256::new();
    let mut encoded = BTreeMap::new();
    for (rel, bytes) in raw_files {
        hasher.update(rel.as_bytes());
        hasher.update([0u8]);
        hasher.update(&bytes);
        hasher.update([0u8]);

        let value = match String::from_utf8(bytes) {
            Ok(text) if !text.starts_with(BINARY_SNAPSHOT_PREFIX) => text,
            Ok(text) => format!("{BINARY_SNAPSHOT_PREFIX}{}", encode_base64(text.as_bytes())),
            Err(err) => {
                let raw = err.into_bytes();
                format!("{BINARY_SNAPSHOT_PREFIX}{}", encode_base64(&raw))
            }
        };
        encoded.insert(rel, value);
    }
    let hash = format!("{:x}", hasher.finalize());
    Ok((encoded, hash))
}

fn collect_files(root: &Path, current: &Path, out: &mut BTreeMap<String, Vec<u8>>) -> Result<()> {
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
            let bytes = std::fs::read(&path)?;
            out.insert(rel, bytes);
        }
    }
    Ok(())
}

/// Restores a snapshot's files (both UTF-8 text and base64-encoded binary assets) into `dir`,
/// ensuring parent directories exist.
pub fn restore_plugin_files(dir: impl AsRef<Path>, files: &BTreeMap<String, String>) -> Result<()> {
    let root = dir.as_ref();
    std::fs::create_dir_all(root)?;
    for (rel, content) in files {
        let dest = root.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if let Some(b64) = content.strip_prefix(BINARY_SNAPSHOT_PREFIX) {
            let bytes = decode_base64(b64).map_err(|msg| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, msg)
            })?;
            std::fs::write(&dest, bytes)?;
        } else {
            std::fs::write(&dest, content)?;
        }
    }
    Ok(())
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(B64_TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn decode_base64(input: &str) -> std::result::Result<Vec<u8>, String> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return Err("invalid base64 length".into());
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.chunks(4) {
        let mut vals = [0u32; 4];
        let mut pad = 0usize;
        for (i, &b) in chunk.iter().enumerate() {
            if b == b'=' {
                pad += 1;
                vals[i] = 0;
            } else {
                vals[i] = match b {
                    b'A'..=b'Z' => (b - b'A') as u32,
                    b'a'..=b'z' => (b - b'a' + 26) as u32,
                    b'0'..=b'9' => (b - b'0' + 52) as u32,
                    b'+' => 62,
                    b'/' => 63,
                    _ => return Err(format!("invalid base64 byte: {b}")),
                };
            }
        }
        let triple = (vals[0] << 18) | (vals[1] << 12) | (vals[2] << 6) | vals[3];
        out.push(((triple >> 16) & 0xFF) as u8);
        if pad < 2 {
            out.push(((triple >> 8) & 0xFF) as u8);
        }
        if pad < 1 {
            out.push((triple & 0xFF) as u8);
        }
    }
    Ok(out)
}
