use crate::{ensure_daemon_running, launcher_lock, print_json, recovery, sibling};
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
    ensure_daemon_running(socket, no_autostart).await?;
    let attachment = call_daemon(socket, "project.attach", json!({"path":path})).await?;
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
        let binary = sibling("bridle-tui");
        let version = Command::new(&binary)
            .arg("--version")
            .output()
            .map_err(|e| recovery::failure("tui-chat", &e.to_string()))?;
        if !version.status.success()
            || String::from_utf8_lossy(&version.stdout).trim()
                != format!("bridle-tui {}", STANDARD.version)
        {
            return Err(
                recovery::failure("tui-chat", "incompatible terminal client version").into(),
            );
        }
        let status = Command::new(binary)
            .arg("--socket")
            .arg(socket)
            .arg("--project")
            .arg(path)
            .status()
            .map_err(|e| recovery::failure("tui-chat", &e.to_string()))?;
        use std::os::unix::process::ExitStatusExt;
        if !status.success() && status.signal() != Some(2) && status.code() != Some(130) {
            return Err(recovery::failure("tui-chat", &status.to_string()).into());
        }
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
