use thiserror::Error;

use crate::capability::Capability;
use crate::fiber::FiberId;

/// Result alias for `bridle-core` kernel operations.
pub type Result<T> = std::result::Result<T, KernelError>;

/// Errors produced by the Bridle microkernel.
#[derive(Debug, Error)]
pub enum KernelError {
    #[error("missing required service '{0}'")]
    MissingService(String),

    #[error("service '{name}' exists but has an incompatible type")]
    ServiceTypeMismatch { name: String },

    #[error("fiber {0} is already disposed")]
    FiberDisposed(FiberId),

    #[error("plugin '{plugin_id}' requires user approval for capabilities: {capabilities:?}")]
    ApprovalRequired {
        plugin_id: String,
        capabilities: Vec<Capability>,
    },

    #[error("plugin '{plugin_id}' failed: {message}")]
    PluginFailure { plugin_id: String, message: String },

    #[error("invalid state transition for fiber {fiber_id}: {reason}")]
    InvalidState { fiber_id: FiberId, reason: String },

    #[error("classification error: {0}")]
    Classification(String),
}
