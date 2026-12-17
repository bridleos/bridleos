//! `bridle-core`: Cordis-inspired microkernel primitives for Bridle.
//!
//! Provides:
//! - Hierarchical [`Context`] and [`FiberId`] / [`FiberState`] lifecycle management with LIFO disposers
//! - Scoped [`ServiceRegistry`] for explicit dependency injection (`inject`)
//! - Topic-prefix [`EventBus`] with drop-safe [`Subscription`] cleanup
//! - Consequence-tiered [`Capability`] and [`PolicyGate`] evaluation
//! - Offline-first [`Classifier`] trait seam (local baseline -> Jev online upgrade)

pub mod capability;
pub mod context;
pub mod error;
pub mod event;
pub mod fiber;
pub mod intelligence;
pub mod service;

pub use capability::{
    Capability, CapabilitySet, ConsequenceTier, PRIVILEGED_HOST_SERVICES, PluginRole,
    PolicyDecision, PolicyGate, is_privileged_host_service,
};
pub use context::{Context, Plugin, PluginSpec};
pub use error::{KernelError, Result};
pub use event::{Event, EventBus, Subscription};
pub use fiber::{Disposer, FiberId, FiberState, async_disposer, sync_disposer};
pub use intelligence::{ChoiceResult, Classifier, DeterministicClassifier, ScoreResult};
pub use service::ServiceRegistry;
