use super::{Daemon, Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Weak,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::{Mutex, OwnedMutexGuard};

/// Serialize creation through publication without blocking other projects.
#[derive(Default)]
pub(super) struct Lifecycle {
    pub(super) closed: tokio::sync::RwLock<bool>,
    paths: Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>,
}

impl Lifecycle {
    pub(super) async fn lock(&self, path: &Path) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.paths.lock().await;
            locks.retain(|_, v| v.strong_count() > 0);
            let entry = locks.entry(path.to_owned()).or_default();
            let lock = entry.upgrade().unwrap_or_default();
            *entry = Arc::downgrade(&lock);
            lock
        };
        lock.lock_owned().await
    }
}

// Correlation only: neither a client ID nor a session ID is a grant.
pub(super) fn new_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!(
        "{}-{}-{}",
        std::process::id(),
        time.as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

impl Daemon {
    pub(super) async fn attach(
        &self,
        path: PathBuf,
        params: Value,
    ) -> Result<Value, (i64, String)> {
        let created = !self.projects.read().await.contains_key(&path);
        if created {
            self.handle_mount(path.clone()).await?;
        }
        let projects = self.projects.read().await;
        let project = projects
            .get(&path)
            .ok_or_else(|| (-32004, "project stopped".to_string()))?;
        let session_id = project.session_id.clone();
        let initial_cursor = project.initial_cursor;
        let name = project.name.clone();
        let active_runs = project.active_runs.clone();
        let supervisor = project.supervisor.clone();
        let manager = project.plugins.clone();
        drop(projects);
        // Take a low-water mark before reading live state. Later events remain
        // readable; replay is notification, never command dispatch.
        let (cursor, reset, replay) = {
            let log = self.event_log.events.read().await;
            let cursor = log.back().map_or(0, |e| e.seq);
            let after = params["cursor"].as_u64().filter(|&n| {
                params["session_id"] == session_id
                    && n >= initial_cursor
                    && n <= cursor
                    && log.front().is_none_or(|e| n >= e.seq - 1)
            });
            let replay: Vec<_> = log
                .iter()
                .filter(|e| {
                    after.is_some_and(|n| e.seq > n)
                        && e.project_path
                            .as_deref()
                            .is_some_and(|p| path == Path::new(p))
                })
                .cloned()
                .collect();
            (cursor, after.is_none(), replay)
        };
        let runs: Vec<_> = active_runs.read().await.keys().cloned().collect();
        let processes = supervisor.list().await;
        let plugins = manager.list_active().await;
        Ok(json!({"path":path,"project":name,"created":created,
            "session_id":session_id,"client_id":new_id(),"cursor":cursor,
            "reset":reset,"events":replay,
            "snapshot":{"active_runs":runs,"processes":processes,"plugins":plugins}}))
    }
}
