use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use bridle_core::Context;
use serde::{Deserialize, Serialize};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

use crate::error::Result;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub name: String,
    pub program: String,
    pub pid: Option<u32>,
    pub running: bool,
}

struct ManagedProcess {
    program: String,
    child: Arc<Mutex<Child>>,
    fiber: Context,
}

/// Supervises background project processes (dev servers, watchers, Godot engine)
/// tied to a project `Context` so unmount/shutdown cleanly terminates all children.
pub struct ProcessSupervisor {
    project_ctx: Context,
    processes: Mutex<HashMap<String, ManagedProcess>>,
}

impl ProcessSupervisor {
    pub fn new(project_ctx: Context) -> Self {
        Self {
            project_ctx,
            processes: Mutex::new(HashMap::new()),
        }
    }

    pub async fn start(
        &self,
        name: impl Into<String>,
        program: impl Into<String>,
        args: &[String],
        cwd: impl AsRef<Path>,
    ) -> Result<ProcessInfo> {
        let name = name.into();
        let program = program.into();

        // Stop any existing process under the same name first.
        let _ = self.stop(&name).await;

        let child = Command::new(&program)
            .args(args)
            .current_dir(cwd.as_ref())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;

        let pid = child.id();
        let shared_child = Arc::new(Mutex::new(child));
        let fiber = self.project_ctx.fork(format!("proc:{name}"))?;

        let cleanup_child = shared_child.clone();
        fiber.on_dispose_async(move || async move {
            let mut guard = cleanup_child.lock().await;
            let _ = guard.start_kill();
            let _ = timeout(Duration::from_millis(500), guard.wait()).await;
        })?;

        self.processes.lock().await.insert(
            name.clone(),
            ManagedProcess {
                program: program.clone(),
                child: shared_child,
                fiber,
            },
        );

        Ok(ProcessInfo {
            name,
            program,
            pid,
            running: true,
        })
    }

    pub async fn stop(&self, name: &str) -> Result<bool> {
        let removed = self.processes.lock().await.remove(name);
        if let Some(proc) = removed {
            proc.fiber.dispose().await;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub async fn list(&self) -> Vec<ProcessInfo> {
        let guard = self.processes.lock().await;
        let mut out = Vec::with_capacity(guard.len());
        for (name, proc) in guard.iter() {
            let mut child = proc.child.lock().await;
            let running = child.try_wait().ok().flatten().is_none();
            out.push(ProcessInfo {
                name: name.clone(),
                program: proc.program.clone(),
                pid: child.id(),
                running,
            });
        }
        out
    }

    pub async fn stop_all(&self) {
        let procs: Vec<ManagedProcess> = {
            let mut guard = self.processes.lock().await;
            guard.drain().map(|(_, v)| v).collect()
        };
        for p in procs {
            p.fiber.dispose().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn supervisor_starts_lists_and_disposes_cleanly() {
        let tmp = tempdir().unwrap();
        let ctx = Context::root();
        let sup = ProcessSupervisor::new(ctx.clone());

        let info = sup
            .start("dev-sleep", "python3", &["-c".into(), "import time; time.sleep(30)".into()], tmp.path())
            .await
            .unwrap();
        assert!(info.running);
        assert!(info.pid.is_some());

        let list = sup.list().await;
        assert_eq!(list.len(), 1);
        assert!(list[0].running);

        assert!(sup.stop("dev-sleep").await.unwrap());
        assert!(sup.list().await.is_empty());

        ctx.dispose().await;
    }
}
