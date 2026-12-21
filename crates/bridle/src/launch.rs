use crate::{ensure_daemon_running, launcher_lock, print_json, recovery};
use bridle_plugin::distribution::{STANDARD, canonical};
use bridle_plugin::{ProjectManifest, resolve_surfaces};
use bridle_rpc::call_daemon;
use serde_json::json;
use std::{
    env,
    io::{self, IsTerminal},
    path::Path,
    process::Command,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub async fn run(
    socket: &Path,
    no_autostart: bool,
    headless: bool,
    invocation: Option<&str>,
) -> Result<()> {
    let path = env::current_dir()?;
    let terminal = io::stdin().is_terminal() && io::stdout().is_terminal();
    let first_use = terminal
        && !headless
        && invocation.is_none()
        && ProjectManifest::find_in_dir(&path).is_none();
    if first_use {
        ensure_daemon_running(socket, no_autostart).await?;
        let setup = crate::init::init_project_dir(&path, None, None, crate::init::Mode::Bare)?;
        setup.activate(socket, &path).await?;
    }
    let display = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|k| env::var_os(k).is_some_and(|s| !s.is_empty()));
    // Pipelines and explicit headless launches don't depend on client configuration.
    let clients = if headless || (!terminal && invocation.is_none()) {
        vec!["cli".to_string()]
    } else {
        let settings = recovery::read()?;
        let disabled: Vec<String> = serde_json::from_value(settings["disabled"].clone())?;
        let personal = settings["personal"].as_str();
        let manifest = ProjectManifest::find_in_dir(&path)
            .map(|_| ProjectManifest::load_from_dir(&path))
            .transpose()?;
        let project = manifest.as_ref().and_then(|(m, _)| m.configured_surface());
        resolve_surfaces(invocation, personal, project, &disabled, display).map_err(|e| {
            let id = invocation
                .or_else(|| {
                    [personal, project]
                        .into_iter()
                        .flatten()
                        .find(|id| !disabled.iter().any(|s| canonical(s) == canonical(id)))
                })
                .unwrap_or("default");
            recovery::failure(id, &e)
        })?
    };
    let tui = clients.iter().any(|id| id == "tui-chat");
    if tui && !terminal {
        return Err("tui-chat requires a terminal; use --headless".into());
    }
    if !first_use {
        ensure_daemon_running(socket, no_autostart).await?;
    }
    let attachment = call_daemon(socket, "project.attach", json!({"path":path})).await?;
    if terminal
        && !headless
        && let Ok((manifest, manifest_path)) = ProjectManifest::load_from_dir(&path)
        && let Err(e) = crate::sync::sync_workspace(&path, &manifest, &manifest_path)
    {
        eprintln!("could not sync BridleOS agent docs: {e}");
    }
    if clients.iter().any(|id| id == "cli") {
        print_json(&attachment);
    }
    if clients.iter().any(|id| id == "web")
        && let Err(e) = web(socket, &path, display).await
    {
        let message = recovery::failure("web", &e.to_string());
        if !tui {
            return Err(message.into());
        }
        eprintln!("{message}");
    }
    if tui {
        terminal_client(
            socket,
            &path,
            attachment["session_id"].as_str().ok_or("missing session")?,
        )
        .await
        .map_err(|e| recovery::failure("tui-chat", &e.to_string()))?;
    }
    Ok(())
}

// Keep a copy outside the client: even SIGKILL cannot run the child's Drop.
struct TerminalLease(rustix::termios::Termios);

impl Drop for TerminalLease {
    fn drop(&mut self) {
        use rustix::termios::{OptionalActions, tcsetattr};
        use std::io::Write;
        let _ = tcsetattr(io::stdin(), OptionalActions::Now, &self.0);
        let _ = io::stdout().write_all(b"\x1b[0m\x1b[?1049l\x1b[?25h");
        let _ = io::stdout().flush();
    }
}

fn surface(data: &str) -> Result<std::path::PathBuf> {
    let manifest: serde_json::Value = serde_json::from_str(data)?;
    let name = manifest["executable"]
        .as_str()
        .ok_or("missing executable")?;
    if manifest["id"] != "tui-chat"
        || manifest["role"] != "conversation"
        || manifest["api"] != STANDARD.surface_api
        || manifest["version"] != STANDARD.version
        || !name.starts_with("bridle-")
        || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    {
        return Err("incompatible terminal surface".into());
    }
    // Never look in the project, preferences, or PATH for executable code.
    Ok(env::current_exe()?.with_file_name(name))
}

async fn terminal_client(socket: &Path, path: &Path, session: &str) -> Result<()> {
    // Replacement is deferred until launch: never evict a live, possibly dirty view.
    // The installer controls this directory, not project or personal settings.
    let installed = env::current_exe()?.with_file_name("tui-chat.surface.json");
    if installed.symlink_metadata().is_ok() {
        let candidate = async {
            use std::os::unix::fs::MetadataExt;
            let trusted = |file: &Path| -> Result<()> {
                let meta = file.symlink_metadata()?;
                if !meta.is_file()
                    || meta.mode() & 0o022 != 0
                    || meta.uid() != installed.parent().unwrap().metadata()?.uid()
                {
                    return Err("untrusted surface installation".into());
                }
                Ok(())
            };
            let dir = installed.parent().unwrap().metadata()?;
            if dir.mode() & 0o022 != 0 || dir.uid() != env::current_exe()?.metadata()?.uid() {
                return Err("writable surface installation".into());
            }
            trusted(&installed)?;
            let binary = surface(&std::fs::read_to_string(&installed)?)?;
            if binary == surface(include_str!("../../../plugins/tui-chat/surface.json"))? {
                return Err("replacement must not overwrite fallback".into());
            }
            trusted(&binary)?;
            run_terminal(&binary, socket, path, session, true).await
        }
        .await;
        match candidate {
            Ok(()) => return Ok(()),
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::Interrupted) =>
            {
                return Err(e);
            }
            Err(e) => eprintln!(
                "{}; launching fallback",
                recovery::failure("tui-chat", &e.to_string())
            ),
        }
    }
    let binary = surface(include_str!("../../../plugins/tui-chat/surface.json"))?;
    run_terminal(&binary, socket, path, session, false).await
}

// Child wrappers may fork. Transfer foreground ownership to the entire group
// and reclaim it before restoring termios or launching another client.
struct Foreground(rustix::process::Pid, Option<rustix::process::Pid>);

impl Drop for Foreground {
    fn drop(&mut self) {
        use rustix::process::{Signal, kill_process_group};
        let _ = kill_process_group(self.0, Signal::KILL);
        if let Some(original) = self.1 {
            // SAFETY: only this thread changes its mask, with no await in between.
            // A background tcsetpgrp otherwise stops the launcher with SIGTTOU.
            unsafe {
                let mut mask: libc::sigset_t = std::mem::zeroed();
                let mut old: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut mask);
                libc::sigaddset(&mut mask, libc::SIGTTOU);
                if libc::pthread_sigmask(libc::SIG_BLOCK, &mask, &mut old) == 0 {
                    let _ = rustix::termios::tcsetpgrp(io::stdin(), original);
                    libc::pthread_sigmask(libc::SIG_SETMASK, &old, std::ptr::null_mut());
                }
            }
        }
    }
}

async fn run_terminal(
    binary: &Path,
    socket: &Path,
    path: &Path,
    session: &str,
    replacement: bool,
) -> Result<()> {
    use std::os::fd::OwnedFd;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let version = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::process::Command::new(binary)
            .arg("--version")
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .output(),
    )
    .await??;
    if !version.status.success()
        || String::from_utf8_lossy(&version.stdout).trim()
            != format!(
                "{} {}",
                binary.file_name().unwrap().to_string_lossy(),
                STANDARD.version
            )
    {
        return Err("incompatible terminal client version".into());
    }
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let _lease = TerminalLease(rustix::termios::tcgetattr(io::stdin())?);
    let mut cmd = tokio::process::Command::new(binary);
    let mut channel = if replacement {
        let (parent, child) = std::os::unix::net::UnixStream::pair()?;
        parent.set_nonblocking(true)?;
        cmd.process_group(0)
            .arg("--handoff")
            .stderr(OwnedFd::from(child));
        Some(tokio::net::UnixStream::from_std(parent)?)
    } else {
        None
    };
    let mut child = cmd
        .arg("--socket")
        .arg(socket)
        .arg("--project")
        .arg(path)
        .arg("--session")
        .arg(session)
        .kill_on_drop(true)
        .spawn()?;
    drop(cmd);
    let _foreground = if replacement {
        use rustix::process::{Pid, Signal, kill_process_group};
        let group =
            Pid::from_raw(child.id().ok_or("missing terminal pid")? as i32).ok_or("invalid pid")?;
        let guard = Foreground(group, rustix::termios::tcgetpgrp(io::stdin()).ok());
        if guard.1.is_some() {
            rustix::termios::tcsetpgrp(io::stdin(), group)?;
            // It may have attempted a terminal read between spawn and tcsetpgrp.
            let _ = kill_process_group(group, Signal::CONT);
        }
        Some(guard)
    } else {
        None
    };
    let supervise = async {
        if let Some(pipe) = &mut channel {
            tokio::time::timeout(Duration::from_secs(3), async {
                let expected = format!("READY {session}\n");
                let mut bytes = vec![0; expected.len()];
                pipe.read_exact(&mut bytes).await?;
                if bytes != expected.as_bytes() {
                    return Err(io::Error::other("invalid surface readiness"));
                }
                pipe.write_all(b"GO\n").await
            })
            .await
            .map_err(|_| {
                io::Error::new(io::ErrorKind::TimedOut, "surface readiness timed out")
            })??;
            // fd 2 is reserved, but stray diagnostics must not block the UI.
            let mut sink = tokio::io::sink();
            tokio::select! {
                result=child.wait()=>return result,
                _=tokio::io::copy(pipe,&mut sink)=>{}
            }
        }
        child.wait().await
    };
    let result = tokio::select! {
        result = supervise => result,
        _ = async {tokio::select! {
            _ = terminate.recv()=>{}, _ = interrupt.recv()=>{}, _ = hangup.recv()=>{}
        }} => Err(io::Error::new(io::ErrorKind::Interrupted,"terminal interrupted")),
    };
    if result.is_err() {
        let _ = child.kill().await;
    }
    let status = result?;
    if !status.success() {
        return Err(status.to_string().into());
    }
    Ok(())
}

async fn web(socket: &Path, path: &Path, display: bool) -> Result<()> {
    // api.start replaces a running gateway. Reuse it across CLI launches.
    let info = {
        let _lock = launcher_lock(socket)?;
        let params = json!({"path":path});
        let info = call_daemon(socket, "api.info", params.clone()).await?;
        if info["running"] == true {
            info
        } else {
            call_daemon(socket, "api.start", params).await?
        }
    };
    let url = info["url"]
        .as_str()
        .ok_or("api.service did not return a URL")?;
    println!("{url}");
    use std::process::Stdio;
    if display
        && let Err(e) = Command::new("xdg-open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    {
        eprintln!("could not open browser: {e}");
    }
    Ok(())
}
