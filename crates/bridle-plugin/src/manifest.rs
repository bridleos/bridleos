use std::collections::BTreeMap;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use bridle_core::{Capability, CapabilitySet, PluginRole, is_privileged_host_service};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::{PluginError, Result};
use crate::schema::validate_schema_definition;

const EXEC_SNAPSHOT_PREFIX: &str = "__bridle_exec__:";
const BINARY_SNAPSHOT_PREFIX: &str = "__bridle_base64__:";

/// Validate a plugin identifier slug (`^[a-z0-9][a-z0-9._-]{0,63}$`, no `..`).
///
/// Prevents path traversal and arbitrary directory deletion when joining plugin IDs
/// onto `./bridle_plugins/` or cache directories.
pub fn validate_plugin_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 64 || id == "." || id == ".." || id.contains("..") {
        return Err(PluginError::InvalidPluginId(id.to_string()));
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(PluginError::InvalidPluginId(id.to_string()));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(PluginError::InvalidPluginId(id.to_string()));
    }
    Ok(())
}

/// Safely resolve `assets_dir` inside `plugin_dir`, rejecting absolute paths, `..`,
/// and escaping symlinks.
pub fn resolve_safe_assets_dir(plugin_dir: &Path, assets_dir: Option<&str>) -> Result<PathBuf> {
    let rel = assets_dir.unwrap_or("./dist");
    let rel_path = Path::new(rel);
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
    {
        return Err(PluginError::PathEscape(format!(
            "assets_dir '{rel}' must be a relative path inside the plugin directory"
        )));
    }
    let canonical_root = std::fs::canonicalize(plugin_dir)?;
    let candidate = canonical_root.join(rel_path);
    let canonical_target = std::fs::canonicalize(&candidate).map_err(|e| {
        PluginError::PathEscape(format!(
            "assets_dir '{}' cannot be resolved: {e}",
            candidate.display()
        ))
    })?;
    if !canonical_target.starts_with(&canonical_root) || !canonical_target.is_dir() {
        return Err(PluginError::PathEscape(format!(
            "assets_dir '{rel}' escapes plugin directory or is not a directory"
        )));
    }
    Ok(canonical_target)
}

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
    pub agent: AgentConfig,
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
        self.configured_surface().unwrap_or("cli")
    }

    pub fn configured_surface(&self) -> Option<&str> {
        if let Some(app) = &self.app {
            app.default_surface.as_deref()
        } else {
            self.project.as_ref()?.default_surface.as_deref()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppMeta {
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    pub default_surface: Option<String>,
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

/// Host-configured coding/agent runner policy in `bridle.toml` (`[agent]`).
///
/// Runner and verification commands live here—never supplied by untrusted RPC callers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    #[serde(default)]
    pub runner_cmd: Vec<String>,
    #[serde(default)]
    pub verify_cmd: Vec<String>,
    #[serde(default)]
    pub protected_paths: Vec<String>,
    #[serde(default)]
    pub require_approval: bool,
    #[serde(default = "default_max_runtime")]
    pub max_runtime_seconds: u64,
    #[serde(default = "default_max_output")]
    pub max_output_bytes: u64,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            runner_cmd: Vec::new(),
            verify_cmd: Vec::new(),
            protected_paths: Vec::new(),
            require_approval: false,
            max_runtime_seconds: default_max_runtime(),
            max_output_bytes: default_max_output(),
        }
    }
}

/// Audit substitutions without persisting potentially sensitive arguments.
pub fn argv_digest(argv: &[String]) -> String {
    let bytes = serde_json::to_vec(argv).expect("string array");
    format!("{:x}", Sha256::digest(bytes))
}

fn default_max_runtime() -> u64 {
    900
}

fn default_max_output() -> u64 {
    65536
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
    pub default_surface: Option<String>,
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
        let manifest: Self = toml::from_str(content)?;
        manifest.validate_static()?;
        Ok(manifest)
    }

    /// Perform static manifest checks (plugin ID slug, runtime consistency, fail-closed schemas).
    pub fn validate_static(&self) -> Result<()> {
        validate_plugin_id(&self.plugin.id)?;
        if self.runtime.kind == RuntimeKind::McpStdio
            && self.runtime.provide.iter().any(|s| s == "mcp.server")
        {
            return Err(PluginError::InvalidManifest {
                plugin_id: self.plugin.id.clone(),
                reason: "an MCP import cannot provide the MCP exporter".into(),
            });
        }
        match self.runtime.kind {
            RuntimeKind::RpcStdio | RuntimeKind::McpStdio => {
                if self.runtime.entrypoint.trim().is_empty() {
                    return Err(PluginError::InvalidManifest {
                        plugin_id: self.plugin.id.clone(),
                        reason: "stdio plugin requires a non-empty runtime.entrypoint".into(),
                    });
                }
            }
            RuntimeKind::StaticAssets => {
                if !self.commands.is_empty() || !self.runtime.provide.is_empty() {
                    return Err(PluginError::InvalidManifest {
                        plugin_id: self.plugin.id.clone(),
                        reason: "static-assets plugin cannot declare commands or provide services"
                            .into(),
                    });
                }
            }
            RuntimeKind::Wasm => {}
        }
        for cmd in &self.commands {
            if cmd.name.starts_with("mcp:") {
                return Err(PluginError::InvalidManifest {
                    plugin_id: self.plugin.id.clone(),
                    reason: "mcp: is reserved for discovered tools".into(),
                });
            }
            if let Some(schema) = &cmd.input_schema
                && let Err(errs) = validate_schema_definition(schema)
            {
                return Err(PluginError::InvalidManifest {
                    plugin_id: self.plugin.id.clone(),
                    reason: format!(
                        "invalid input_schema for command '{}': {}",
                        cmd.name,
                        errs.join("; ")
                    ),
                });
            }
            if let Some(schema) = &cmd.output_schema
                && let Err(errs) = validate_schema_definition(schema)
            {
                return Err(PluginError::InvalidManifest {
                    plugin_id: self.plugin.id.clone(),
                    reason: format!(
                        "invalid output_schema for command '{}': {}",
                        cmd.name,
                        errs.join("; ")
                    ),
                });
            }
        }
        Ok(())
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

    /// Full capability set enforced by `PolicyGate`, automatically including:
    /// - `Capability::ProcessSpawn` for unsandboxed stdio runtimes (`rpc-stdio`, `mcp-stdio`),
    /// - `Capability::ServiceProvideHost` for host plugins or privileged service providers,
    /// - any per-command `required_capabilities`.
    pub fn effective_capabilities(&self, role_override: Option<PluginRole>) -> CapabilitySet {
        let mut caps = self.capability_set();
        if matches!(
            self.runtime.kind,
            RuntimeKind::RpcStdio | RuntimeKind::McpStdio
        ) {
            caps.insert(Capability::ProcessSpawn);
        }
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

/// Captures all files (UTF-8 text and binary assets) in a plugin directory, preserves
/// executable mode bits, rejects symlinks, and computes a length-prefixed SHA-256 hash.
pub fn bundle_plugin_dir(dir: impl AsRef<Path>) -> Result<(BTreeMap<String, String>, String)> {
    let root = dir.as_ref();
    let mut raw_files: BTreeMap<String, (Vec<u8>, bool)> = BTreeMap::new();
    collect_files(root, root, &mut raw_files)?;

    let mut hasher = Sha256::new();
    let mut encoded = BTreeMap::new();
    for (rel, (bytes, is_exec)) in raw_files {
        // Length-prefixed digest prevents NUL-boundary collision forgery.
        hasher.update((rel.len() as u64).to_le_bytes());
        hasher.update(rel.as_bytes());
        hasher.update([u8::from(is_exec)]);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);

        let body = match String::from_utf8(bytes) {
            Ok(text)
                if !text.starts_with(BINARY_SNAPSHOT_PREFIX)
                    && !text.starts_with(EXEC_SNAPSHOT_PREFIX) =>
            {
                text
            }
            Ok(text) => format!("{BINARY_SNAPSHOT_PREFIX}{}", encode_base64(text.as_bytes())),
            Err(err) => {
                let raw = err.into_bytes();
                format!("{BINARY_SNAPSHOT_PREFIX}{}", encode_base64(&raw))
            }
        };
        let value = if is_exec {
            format!("{EXEC_SNAPSHOT_PREFIX}{body}")
        } else {
            body
        };
        encoded.insert(rel, value);
    }
    let hash = format!("{:x}", hasher.finalize());
    Ok((encoded, hash))
}

fn collect_files(
    root: &Path,
    current: &Path,
    out: &mut BTreeMap<String, (Vec<u8>, bool)>,
) -> Result<()> {
    let mut entries: Vec<std::fs::DirEntry> = std::fs::read_dir(current)?
        .filter_map(|e| e.ok())
        .collect();
    entries.sort_by_key(|e| e.path());

    for entry in entries {
        let ftype = entry.file_type()?;
        let path = entry.path();
        if ftype.is_symlink() {
            return Err(PluginError::PathEscape(format!(
                "symlinks are forbidden in plugin directories: {}",
                path.display()
            )));
        }
        if ftype.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') || name == "__pycache__" || name == "target" {
                continue;
            }
            collect_files(root, &path, out)?;
        } else if ftype.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = std::fs::read(&path)?;
            #[cfg(unix)]
            let is_exec = std::fs::metadata(&path)?.permissions().mode() & 0o111 != 0;
            #[cfg(not(unix))]
            let is_exec = false;
            out.insert(rel, (bytes, is_exec));
        }
    }
    Ok(())
}

/// Validate a relative snapshot file key (rejects absolute paths and `..`).
pub fn validate_relative_bundle_path(rel: &str) -> Result<()> {
    let p = Path::new(rel);
    if rel.is_empty()
        || p.is_absolute()
        || p.components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(PluginError::PathEscape(format!(
            "invalid relative file path in plugin bundle: '{rel}'"
        )));
    }
    Ok(())
}

pub(crate) fn snapshot_bytes(content: &str) -> Result<(bool, Vec<u8>)> {
    let (is_exec, rest) = match content.strip_prefix(EXEC_SNAPSHOT_PREFIX) {
        Some(r) => (true, r),
        None => (false, content),
    };
    let bytes = if let Some(b64) = rest.strip_prefix(BINARY_SNAPSHOT_PREFIX) {
        decode_base64(b64).map_err(|msg| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, msg)
        })?
    } else {
        rest.as_bytes().to_vec()
    };
    Ok((is_exec, bytes))
}

/// Restores a snapshot's files (both UTF-8 text and base64-encoded binary assets) into `dir`
/// atomically via temp-file + rename (avoiding `ETXTBSY` on running binaries) and restores
/// executable mode bits.
pub fn restore_plugin_files(dir: impl AsRef<Path>, files: &BTreeMap<String, String>) -> Result<()> {
    let root = dir.as_ref();
    std::fs::create_dir_all(root)?;
    for (rel, content) in files {
        validate_relative_bundle_path(rel)?;
        let dest = root.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let (is_exec, bytes) = snapshot_bytes(content)?;

        // Write to sibling temp file and rename atomically to avoid ETXTBSY / partial writes.
        let file_name = dest
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file");
        let tmp_path = dest.with_file_name(format!(".{file_name}.bridle-tmp"));
        std::fs::write(&tmp_path, &bytes)?;
        #[cfg(unix)]
        if is_exec {
            std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&tmp_path, &dest)?;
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
