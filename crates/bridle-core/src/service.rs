use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use crate::error::{KernelError, Result};

type DynService = Arc<dyn Any + Send + Sync>;

/// Scoped, name-keyed dependency injection registry.
///
/// Child registries inherit services from their parent while allowing local
/// overrides or project-scoped services without leaking upward.
#[derive(Clone, Default)]
pub struct ServiceRegistry {
    parent: Option<Box<ServiceRegistry>>,
    services: Arc<RwLock<HashMap<String, DynService>>>,
}

impl ServiceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a child registry that falls back to `self` on lookup.
    pub fn child(&self) -> Self {
        Self {
            parent: Some(Box::new(self.clone())),
            services: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Register a service under `name` in the current scope.
    pub fn provide<T: Send + Sync + 'static>(&self, name: impl Into<String>, service: Arc<T>) {
        self.services
            .write()
            .expect("service registry lock poisoned")
            .insert(name.into(), service);
    }

    /// Remove a service from the current scope only. Returns `true` if removed.
    pub fn remove(&self, name: &str) -> bool {
        self.services
            .write()
            .expect("service registry lock poisoned")
            .remove(name)
            .is_some()
    }

    /// Check whether `name` is available in this scope or any ancestor scope.
    pub fn has(&self, name: &str) -> bool {
        if self
            .services
            .read()
            .expect("service registry lock poisoned")
            .contains_key(name)
        {
            return true;
        }
        self.parent.as_deref().is_some_and(|p| p.has(name))
    }

    /// Resolve a typed service by `name`, walking parent scopes if needed.
    pub fn get<T: Send + Sync + 'static>(&self, name: &str) -> Result<Arc<T>> {
        let local = self
            .services
            .read()
            .expect("service registry lock poisoned")
            .get(name)
            .cloned();

        if let Some(svc) = local {
            return svc
                .downcast::<T>()
                .map_err(|_| KernelError::ServiceTypeMismatch {
                    name: name.to_string(),
                });
        }

        if let Some(parent) = &self.parent {
            return parent.get::<T>(name);
        }

        Err(KernelError::MissingService(name.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyFs {
        root: String,
    }

    #[test]
    fn scoped_lookup_and_removal() {
        let root = ServiceRegistry::new();
        root.provide(
            "fs",
            Arc::new(DummyFs {
                root: "/global".into(),
            }),
        );

        let project = root.child();
        assert!(project.has("fs"));
        assert_eq!(project.get::<DummyFs>("fs").unwrap().root, "/global");

        // Project-local override does not mutate parent.
        project.provide(
            "fs",
            Arc::new(DummyFs {
                root: "/project".into(),
            }),
        );
        assert_eq!(project.get::<DummyFs>("fs").unwrap().root, "/project");
        assert_eq!(root.get::<DummyFs>("fs").unwrap().root, "/global");

        // Removing local override falls back to parent.
        assert!(project.remove("fs"));
        assert_eq!(project.get::<DummyFs>("fs").unwrap().root, "/global");
    }
}
