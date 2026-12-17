use bridle_core::Capability;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, PluginError>;

#[derive(Debug, Error)]
pub enum PluginError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("manifest TOML parse error: {0}")]
    Toml(#[from] toml::de::Error),

    #[error("JSON-RPC error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("kernel error: {0}")]
    Core(#[from] bridle_core::KernelError),

    #[error("store error: {0}")]
    Store(#[from] bridle_store::StoreError),

    #[error("plugin '{plugin_id}' failed health check: {reason}")]
    HealthCheckFailed { plugin_id: String, reason: String },

    #[error("plugin '{plugin_id}' protocol error: {message}")]
    Protocol { plugin_id: String, message: String },

    #[error("plugin '{plugin_id}' requires user approval for capabilities: {capabilities:?}")]
    ApprovalRequired {
        plugin_id: String,
        capabilities: Vec<Capability>,
    },

    #[error("invalid arguments for command '{command}': {}", errors.join("; "))]
    InvalidArguments {
        command: String,
        errors: Vec<String>,
    },

    #[error("command '{command}' requires ungranted capability '{capability}'")]
    MissingCapability {
        command: String,
        capability: Capability,
    },

    #[error("privileged service violation for '{service}' by plugin '{plugin_id}': {reason}")]
    PrivilegedServiceViolation {
        service: String,
        plugin_id: String,
        reason: String,
    },

    #[error("invalid plugin id '{0}': must match ^[a-z0-9][a-z0-9._-]{{0,63}}$")]
    InvalidPluginId(String),

    #[error("invalid manifest for plugin '{plugin_id}': {reason}")]
    InvalidManifest { plugin_id: String, reason: String },

    #[error("duplicate command '{command}' already registered by plugin '{existing_plugin}'")]
    DuplicateCommand {
        command: String,
        existing_plugin: String,
    },

    #[error("path escape rejected: {0}")]
    PathEscape(String),

    #[error("lockfile hash mismatch for plugin '{plugin_id}': expected {expected}, got {actual}")]
    LockfileMismatch {
        plugin_id: String,
        expected: String,
        actual: String,
    },

    #[error("plugin source error for '{plugin_id}': {message}")]
    SourceError { plugin_id: String, message: String },

    #[error("not found: {0}")]
    NotFound(String),

    #[error("unsupported runtime: {0}")]
    UnsupportedRuntime(String),
}
