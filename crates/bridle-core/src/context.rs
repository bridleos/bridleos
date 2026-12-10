use std::future::Future;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tracing::{debug, info};

use crate::capability::{CapabilitySet, PolicyDecision, PolicyGate};
use crate::error::{KernelError, Result};
use crate::event::{Event, EventBus, Subscription};
use crate::fiber::{Disposer, FiberId, FiberState, async_disposer, sync_disposer};
use crate::service::ServiceRegistry;

/// Declarative metadata for a plugin mounted into a `Context`.
#[derive(Debug, Clone)]
pub struct PluginSpec {
    pub id: String,
    pub inject: Vec<String>,
    pub capabilities: CapabilitySet,
}

/// In-process or adapter-backed plugin trait.
///
/// External runtimes (JSON-RPC stdio, WASM/Wasmtime) implement this trait so
/// the kernel treats built-in and out-of-process plugins identically.
#[async_trait]
pub trait Plugin: Send + Sync {
    fn spec(&self) -> PluginSpec;

    /// Mount the plugin into its dedicated child `Context`.
    /// Any effects registered via `ctx.on_dispose(...)` or `ctx.provide_service(...)`
    /// are automatically cleaned up when this plugin's fiber is disposed.
    async fn apply(&self, ctx: &Context) -> Result<()>;
}

struct FiberInner {
    id: FiberId,
    name: String,
    state: Mutex<FiberState>,
    disposers: Mutex<Vec<Disposer>>,
    children: Mutex<Vec<Context>>,
}

/// Cordis-inspired hierarchical execution context.
///
/// Each `Context` owns a `Fiber`, a scoped `ServiceRegistry`, and a shared `EventBus`.
/// Disposing a `Context` cascades to all child contexts and runs all registered
/// disposers in strict LIFO order.
#[derive(Clone)]
pub struct Context {
    inner: Arc<FiberInner>,
    services: ServiceRegistry,
    events: EventBus,
    grants: Arc<Mutex<CapabilitySet>>,
}

impl Context {
    /// Create a new root kernel context.
    pub fn root() -> Self {
        Self {
            inner: Arc::new(FiberInner {
                id: FiberId::next(),
                name: "root".into(),
                state: Mutex::new(FiberState::Active),
                disposers: Mutex::new(Vec::new()),
                children: Mutex::new(Vec::new()),
            }),
            services: ServiceRegistry::new(),
            events: EventBus::new(),
            grants: Arc::new(Mutex::new(CapabilitySet::new())),
        }
    }

    pub fn id(&self) -> FiberId {
        self.inner.id
    }

    pub fn name(&self) -> &str {
        &self.inner.name
    }

    pub fn state(&self) -> FiberState {
        self.inner.state.lock().expect("state lock poisoned").clone()
    }

    pub fn events(&self) -> &EventBus {
        &self.events
    }

    /// Create a child context (e.g., for a mounted project or plugin).
    pub fn fork(&self, name: impl Into<String>) -> Result<Self> {
        if self.state() == FiberState::Disposed {
            return Err(KernelError::FiberDisposed(self.id()));
        }

        let child = Self {
            inner: Arc::new(FiberInner {
                id: FiberId::next(),
                name: name.into(),
                state: Mutex::new(FiberState::Active),
                disposers: Mutex::new(Vec::new()),
                children: Mutex::new(Vec::new()),
            }),
            services: self.services.child(),
            events: self.events.clone(),
            grants: Arc::new(Mutex::new(
                self.grants.lock().expect("grants lock poisoned").clone(),
            )),
        };

        self.inner
            .children
            .lock()
            .expect("children lock poisoned")
            .push(child.clone());

        Ok(child)
    }

    /// Grant capabilities in this context (e.g., loaded from `.bridle/state.db`).
    pub fn grant_capabilities(&self, caps: impl IntoIterator<Item = crate::capability::Capability>) {
        let mut grants = self.grants.lock().expect("grants lock poisoned");
        grants.extend(caps);
    }

    /// Register a synchronous cleanup callback to run when this context is disposed.
    pub fn on_dispose<F>(&self, f: F) -> Result<()>
    where
        F: FnOnce() + Send + 'static,
    {
        if self.state() == FiberState::Disposed {
            return Err(KernelError::FiberDisposed(self.id()));
        }
        self.inner
            .disposers
            .lock()
            .expect("disposers lock poisoned")
            .push(sync_disposer(f));
        Ok(())
    }

    /// Register an async cleanup callback to run when this context is disposed.
    pub fn on_dispose_async<F, Fut>(&self, f: F) -> Result<()>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        if self.state() == FiberState::Disposed {
            return Err(KernelError::FiberDisposed(self.id()));
        }
        self.inner
            .disposers
            .lock()
            .expect("disposers lock poisoned")
            .push(async_disposer(f));
        Ok(())
    }

    /// Provide a service in this context's scope, automatically removing it on dispose.
    pub fn provide_service<T: Send + Sync + 'static>(
        &self,
        name: impl Into<String>,
        service: Arc<T>,
    ) -> Result<()> {
        let name = name.into();
        self.services.provide(name.clone(), service);
        let registry = self.services.clone();
        self.on_dispose(move || {
            registry.remove(&name);
        })
    }

    /// Resolve a service from this context or any ancestor context.
    pub fn service<T: Send + Sync + 'static>(&self, name: &str) -> Result<Arc<T>> {
        self.services.get::<T>(name)
    }

    /// Check whether a named service is available in this scope or any ancestor.
    pub fn has_service(&self, name: &str) -> bool {
        self.services.has(name)
    }

    /// Subscribe to events on the kernel bus.
    pub fn subscribe(&self, topic_prefix: impl Into<String>) -> Subscription {
        self.events.subscribe(topic_prefix)
    }

    /// Emit an event onto the kernel bus.
    pub fn emit(&self, event: Event) {
        self.events.emit(event);
    }

    /// Mount a plugin into a new child context after verifying `inject` dependencies
    /// and consequence-tiered capability grants.
    pub async fn mount_plugin<P: Plugin>(&self, plugin: &P) -> Result<Context> {
        let spec = plugin.spec();

        // 1. Check required service dependencies (`inject`).
        for dep in &spec.inject {
            if !self.has_service(dep) {
                return Err(KernelError::MissingService(dep.clone()));
            }
        }

        // 2. Evaluate consequence-tiered capability policy.
        let decision = {
            let granted = self.grants.lock().expect("grants lock poisoned");
            PolicyGate::evaluate(&spec.capabilities, &granted)
        };

        match decision {
            PolicyDecision::AutoApply => {
                debug!(plugin = %spec.id, "auto-applying Tier 0 plugin");
            }
            PolicyDecision::AutoApplySandboxed { audited } => {
                info!(plugin = %spec.id, ?audited, "auto-applying Tier 1 sandboxed plugin");
            }
            PolicyDecision::RequiresApproval { pending } => {
                return Err(KernelError::ApprovalRequired {
                    plugin_id: spec.id,
                    capabilities: pending,
                });
            }
        }

        // 3. Fork child context and apply plugin. Roll back cleanly on failure.
        let child = self.fork(spec.id.clone())?;
        if let Err(err) = plugin.apply(&child).await {
            *child.inner.state.lock().expect("state lock poisoned") =
                FiberState::Failed(err.to_string());
            child.dispose().await;
            return Err(err);
        }

        Ok(child)
    }

    /// Dispose this context, cascading to all children first and then running
    /// all registered disposers in LIFO order. Idempotent.
    pub fn dispose(&self) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            {
                let mut state = self.inner.state.lock().expect("state lock poisoned");
                if *state == FiberState::Disposed {
                    return;
                }
                *state = FiberState::Disposed;
            }

            // Dispose children in reverse mount order.
            let children: Vec<Context> = {
                let mut lock = self.inner.children.lock().expect("children lock poisoned");
                std::mem::take(&mut *lock)
            };
            for child in children.into_iter().rev() {
                child.dispose().await;
            }

            // Run this fiber's disposers in LIFO order.
            let disposers: Vec<Disposer> = {
                let mut lock = self.inner.disposers.lock().expect("disposers lock poisoned");
                std::mem::take(&mut *lock)
            };
            for disposer in disposers.into_iter().rev() {
                disposer().await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::Capability;
    use std::sync::atomic::AtomicUsize;

    struct SongPlugin {
        caps: CapabilitySet,
        order: Arc<Mutex<Vec<&'static str>>>,
    }

    #[async_trait]
    impl Plugin for SongPlugin {
        fn spec(&self) -> PluginSpec {
            PluginSpec {
                id: "song-to-html".into(),
                inject: vec!["fs".into()],
                capabilities: self.caps.clone(),
            }
        }

        async fn apply(&self, ctx: &Context) -> Result<()> {
            let log1 = self.order.clone();
            ctx.on_dispose(move || log1.lock().unwrap().push("first"))?;
            let log2 = self.order.clone();
            ctx.on_dispose(move || log2.lock().unwrap().push("second"))?;
            Ok(())
        }
    }

    #[tokio::test]
    async fn mount_enforces_inject_and_tier2_approval() {
        let root = Context::root();
        let order = Arc::new(Mutex::new(Vec::new()));
        let plugin = SongPlugin {
            caps: CapabilitySet::from([Capability::FsRead, Capability::UiView]),
            order: order.clone(),
        };

        // Missing "fs" service fails fast.
        assert!(matches!(
            root.mount_plugin(&plugin).await,
            Err(KernelError::MissingService(ref s)) if s == "fs"
        ));

        // Provide "fs" service -> Tier 0/1 plugin mounts automatically.
        root.provide_service("fs", Arc::new(AtomicUsize::new(1)))
            .unwrap();
        let fiber = root.mount_plugin(&plugin).await.unwrap();
        assert_eq!(fiber.state(), FiberState::Active);

        // Disposing runs disposers in LIFO order.
        fiber.dispose().await;
        assert_eq!(fiber.state(), FiberState::Disposed);
        assert_eq!(*order.lock().unwrap(), vec!["second", "first"]);

        // Escalating to Tier 2 (`fs.write`) requires explicit approval.
        let write_plugin = SongPlugin {
            caps: CapabilitySet::from([Capability::FsRead, Capability::FsWrite]),
            order: order.clone(),
        };
        assert!(matches!(
            root.mount_plugin(&write_plugin).await,
            Err(KernelError::ApprovalRequired { .. })
        ));

        // Granting `fs.write` allows mounting.
        root.grant_capabilities([Capability::FsWrite]);
        let fiber2 = root.mount_plugin(&write_plugin).await.unwrap();
        assert_eq!(fiber2.state(), FiberState::Active);

        // Disposing root cascades cleanly to children.
        root.dispose().await;
        assert_eq!(fiber2.state(), FiberState::Disposed);
    }
}
