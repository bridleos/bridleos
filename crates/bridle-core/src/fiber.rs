use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

static NEXT_FIBER_ID: AtomicU64 = AtomicU64::new(1);

/// Unique identifier for a mounted plugin or child context fiber.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FiberId(u64);

impl FiberId {
    pub fn next() -> Self {
        Self(NEXT_FIBER_ID.fetch_add(1, Ordering::Relaxed))
    }

    pub fn as_u64(self) -> u64 {
        self.0
    }
}

impl fmt::Display for FiberId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "fiber#{}", self.0)
    }
}

/// Lifecycle state of a mounted fiber.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FiberState {
    /// Waiting on missing `inject` dependencies.
    Pending,
    /// Waiting on explicit user approval for Tier 2 capabilities.
    PendingApproval,
    /// Mounted and running.
    Active,
    /// Currently hot-reloading.
    Reloading,
    /// Cleanly torn down; all disposers executed.
    Disposed,
    /// Failed during mount or runtime.
    Failed(String),
}

/// A reversible cleanup obligation owned by a `Fiber`.
pub type Disposer = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

/// Helper to wrap a synchronous cleanup closure into a `Disposer`.
pub fn sync_disposer<F>(f: F) -> Disposer
where
    F: FnOnce() + Send + 'static,
{
    Box::new(move || {
        Box::pin(async move {
            f();
        })
    })
}

/// Helper to wrap an async cleanup closure into a `Disposer`.
pub fn async_disposer<F, Fut>(f: F) -> Disposer
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    Box::new(move || Box::pin(f()))
}
