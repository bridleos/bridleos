mod catalog;
mod init;
mod launch;
#[path = "../../../plugins/adaptation-planner/planner.rs"]
mod planner;
mod recovery;
mod sync;
#[cfg(target_os = "linux")]
mod tool;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use bridle_core::CapabilitySet;
use bridle_plugin::{
    BootstrapOptions, bootstrap_app_template, materialize_plugins, plugin_contract,
    scaffold_python_plugin, validate_plugin_dir,
};
use bridle_rpc::{call_daemon, default_socket_path};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

#[derive(Debug, Parser)]
#[command(name = "bridleos", about = "Attach to the current project (print session JSON in a pipeline), or run a command")]
struct Cli {
    /// Unix socket path for bridled.
    #[arg(long, global = true)]
    socket: Option<PathBuf>,

    /// Do not auto-start bridled if the socket is unavailable.
    #[arg(long, global = true, default_value_t = false)]
    no_autostart: bool,

    /// Attach and print session JSON without opening any surface.
    #[arg(long, conflicts_with = "safe")]
    headless: bool,

    /// Select one client for this launch only (tui-chat, web, cli).
    #[arg(long, conflicts_with_all = ["safe", "headless"])]
    surface: Option<String>,

    /// Local recovery only: list (default), disable ID, restore (use CLI), or reset defaults.
    #[arg(long, num_args = 0..=2, value_name = "ACTION")]
    safe: Option<Vec<String>>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Find or verify a local tool. Activation requires the exact reviewed SHA-256.
    #[cfg(target_os = "linux")]
    Tool {
        request: String,
        #[arg(long, conflicts_with_all=["args", "rollback"])]
        approve: Option<String>,
        #[arg(long, conflicts_with="rollback")]
        args: Option<String>,
        #[arg(long)]
        rollback: bool,
    },
    /// Bootstrap `./bridle_plugins/` from `bridle.toml` (verifying `bridle.lock`) and mount the app.
    Up {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Optional app template directory containing `bridle.toml` to copy into `path`.
        #[arg(long)]
        app: Option<PathBuf>,
        /// Re-compute and update `bridle.lock` hashes if plugin sources changed.
        #[arg(long, default_value_t = false)]
        update_lock: bool,
        /// Only materialize `./bridle_plugins/` and `bridle.lock`; do not mount into bridled.
        #[arg(long, default_value_t = false)]
        no_mount: bool,
    },
    /// Tear down and unmount a BridleOS app/project in `path` (alias for `unmount`).
    Down {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// List typed commands exposed by active plugins in a mounted project.
    Commands {
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// List services provided by active plugins in a mounted project.
    Services {
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Detect project shape, create `.bridle/bridle.toml`, and mount it in one step.
    Init {
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Optional explicit project name.
        #[arg(long)]
        name: Option<String>,
        /// Optional profile override (music, web-api, godot, blank).
        #[arg(long)]
        profile: Option<String>,
        /// Only generate files; do not mount into bridled.
        #[arg(long, default_value_t = false)]
        no_mount: bool,
    },
    /// Show daemon uptime, mounted projects, and active plugins.
    Status,
    /// Mount a project directory containing `.bridle/bridle.toml`.
    Mount {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Unmount a project directory and dispose its plugin fibers.
    Unmount {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Execute a command exposed by a mounted plugin.
    Run {
        command: String,
        /// JSON object of arguments for the command.
        #[arg(long, default_value = "{}")]
        args: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Manage and author plugins.
    Plugin {
        #[command(subcommand)]
        action: PluginCommands,
    },
    /// Compact and search project semantic memory (libSQL vectors + FTS5).
    Memory {
        #[command(subcommand)]
        action: MemoryCommands,
    },
    /// Classify an input and route it to the best local or cloud model.
    Route { input: String },
    /// Cactus Needle shadow predictions, feedback, and LoRA JSONL training export.
    Trace {
        #[command(subcommand)]
        action: TraceCommands,
    },
    /// View per-project user rhythm, top command habits, and LoRA adapters.
    Rhythm {
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Supervise background project processes (dev servers, engines, watchers).
    Process {
        #[command(subcommand)]
        action: ProcessCommands,
    },
    /// Launch the local `api.service` HTTP/SSE gateway serving a static UI bundle (or fallback shell).
    Ui {
        #[arg(long, default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        port: Option<u16>,
        /// Optional static `dist/` directory (auto-resolved from `[surface.web].ui_plugin` if omitted).
        #[arg(long)]
        ui_dir: Option<PathBuf>,
        /// Allow launching without an approved `api.service` host plugin mounted.
        #[arg(long, default_value_t = false)]
        standalone: bool,
        /// Open the surface URL automatically with xdg-open.
        #[arg(long, default_value_t = false)]
        open: bool,
    },
    /// Start, inspect, or cancel daemon-owned headless agent runs.
    Agent {
        #[command(subcommand)]
        action: AgentCommands,
    },
    /// Gracefully shut down bridled.
    Shutdown,
}

#[derive(Debug, Subcommand)]
enum AgentCommands {
    /// Start a headless agent run inside a bwrap-confined workspace (uses `[agent]` in bridle.toml).
    Start {
        objective: String,
        /// Optional idempotency key to prevent duplicate runs.
        #[arg(long)]
        idempotency_key: Option<String>,
        /// Hold the run in `blocked` state until explicitly approved.
        #[arg(long, default_value_t = false)]
        require_approval: bool,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Approve and launch a `blocked` agent run.
    Approve {
        run_id: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Deny and cancel a `blocked` agent run.
    Deny {
        run_id: String,
        #[arg(long, default_value = "denied by user")]
        reason: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Check status of an agent run.
    Status {
        run_id: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Retrieve full result, diff, and verification evidence of an agent run.
    Result {
        run_id: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// List ordered events for an agent run.
    Events {
        run_id: String,
        #[arg(long, default_value_t = 0)]
        after_seq: i64,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Cancel a running agent run and terminate its child process group.
    Cancel {
        run_id: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum PluginCommands {
    /// List active plugins for a mounted project.
    List {
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Blue/green hot-reload a plugin from disk.
    Reload {
        plugin_id: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Approve Tier 2 capabilities for a plugin and mount/reload it.
    Approve {
        plugin_id: String,
        /// Capability names (e.g. fs.write, store.schema).
        capabilities: Vec<String>,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Roll back a plugin to its previous snapshot in libSQL.
    Rollback {
        plugin_id: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Inspect an active plugin's files, grants, and latest snapshot.
    Inspect {
        plugin_id: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Atomically stage, validate, and hot-reload file patches (JSON object {path: content}).
    Mutate {
        plugin_id: String,
        #[arg(long)]
        files_json: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Scaffold a new runnable Python rpc-stdio plugin.
    Scaffold {
        dir: PathBuf,
        #[arg(long)]
        id: String,
        #[arg(long)]
        command: String,
        #[arg(long, default_value = "Bridle plugin")]
        description: String,
    },
    /// Dry-run parse, capability check, and ping a plugin directory.
    Validate { dir: PathBuf },
    /// Print the machine-readable plugin contract (manifest + JSON-RPC spec).
    Contract,
}

#[derive(Debug, Subcommand)]
enum MemoryCommands {
    /// Compact recent turns into an embedded synopsis in `.bridle/state.db`.
    Compact {
        #[arg(long, default_value_t = 20)]
        limit: i64,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Search compacted synopses via vector cosine distance or FTS5.
    Search {
        query: String,
        #[arg(long, default_value = "vector")]
        mode: String,
        #[arg(long, default_value_t = 5)]
        limit: i64,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum TraceCommands {
    /// Run Cactus Needle shadow-mode prediction against curated traces.
    Predict {
        input: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Label a trace (`accepted`, `undone`, or `corrected`).
    Feedback {
        trace_id: i64,
        feedback: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Export curated traces to a `cactus finetune`-ready JSONL file.
    Export {
        #[arg(long)]
        output: Option<PathBuf>,
        #[arg(long, default_value_t = 500)]
        limit: i64,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum ProcessCommands {
    /// Start a supervised background process for a project.
    Start {
        name: String,
        program: String,
        args: Vec<String>,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// Stop a supervised process by name.
    Stop {
        name: String,
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
    /// List supervised processes for a project.
    List {
        #[arg(long, default_value = ".")]
        path: PathBuf,
    },
}

fn resolve_path(p: &Path) -> String {
    std::fs::canonicalize(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .display()
        .to_string()
}

fn print_json(val: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string())
    );
}

fn sibling(name: &str) -> PathBuf {
    std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name(name))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

fn launcher_lock(socket: &Path) -> std::io::Result<std::fs::File> {
    let mut name = socket.as_os_str().to_owned();
    name.push(".launch.lock");
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(name)?;
    lock.lock()?;
    Ok(lock)
}

/// Ensure `bridled` is reachable on `socket`, spawning it detached in the background if needed.
async fn ensure_daemon_running(
    socket: &Path,
    no_autostart: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let ready = || async {
        tokio::time::timeout(Duration::from_secs(2), call_daemon(socket, "daemon.status", json!({}))).await.is_ok_and(|result| result.is_ok_and(|v| v["mounted_projects"].is_array()))
    };
    if ready().await {
        return Ok(());
    }
    if no_autostart {
        return Err(format!("bridled is not running on {}", socket.display()).into());
    }

    // Serialize cold starts per socket. Keep the lock file: unlinking it would let
    // a new launcher lock a different inode while another waiter holds this one.
    if let Some(parent) = socket.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _lock = launcher_lock(socket)?;
    use std::io::ErrorKind::{ConnectionRefused, NotFound};
    match tokio::net::UnixStream::connect(socket).await {
        Ok(_) if ready().await => return Ok(()),
        Ok(_) => return Err("socket is occupied but bridled is not responding".into()),
        Err(e) if matches!(e.kind(), NotFound | ConnectionRefused) => {}
        Err(e) => return Err(e.into()),
    }

    // The daemon unlinks stale sockets before bind. Never pass it an unrelated file.
    use std::os::unix::fs::FileTypeExt;
    match socket.symlink_metadata() {
        Ok(meta) if !meta.file_type().is_socket() => {
            return Err(format!("refusing to replace non-socket {}", socket.display()).into());
        }
        Err(e) if e.kind() != NotFound => return Err(e.into()),
        _ => {}
    }

    // Prefer sibling `bridled` binary next to `bridleos`, otherwise fall back to PATH.
    let daemon_bin = sibling("bridled");

    use std::os::unix::process::CommandExt;
    let mut child = std::process::Command::new(&daemon_bin)
        .process_group(0)
        .arg("--socket")
        .arg(socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to auto-start '{}': {e}", daemon_bin.display()))?;

    for _ in 0..40 {
        if let Some(status) = child.try_wait()? {
            return Err(format!("bridled exited during startup: {status}").into());
        }
        if ready().await {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let _ = child.kill();
    let _ = child.wait();
    Err(format!(
        "bridled was spawned but did not respond on {} within 2s",
        socket.display()
    )
    .into())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let socket = cli.socket.unwrap_or_else(default_socket_path);

    if let Some(args) = cli.safe {
        if cli.command.is_some() {
            return Err("--safe cannot run project commands".into());
        }
        return recovery::safe(&args);
    }
    let Some(command) = cli.command else {
        return launch::run(
            &socket,
            cli.no_autostart,
            cli.headless,
            cli.surface.as_deref(),
        )
        .await;
    };
    if cli.headless || cli.surface.is_some() {
        return Err("launch options cannot be combined with a command".into());
    }
    match command {
        #[cfg(target_os = "linux")]
        Commands::Tool { request, approve, args, rollback } => {
            ensure_daemon_running(&socket, cli.no_autostart).await?;
            let _lock = launcher_lock(&socket)?;
            let result = tool::run(&socket, &request, approve.as_deref(), args, rollback).await?;
            print_json(&result);
        }
        Commands::Up {
            path,
            app,
            update_lock,
            no_mount,
        } => {
            std::fs::create_dir_all(&path)?;
            if let Some(app_dir) = app {
                bootstrap_app_template(&app_dir, &path)?;
            }
            let report = materialize_plugins(
                &path,
                &BootstrapOptions {
                    update_lock,
                    ..Default::default()
                },
            )?;
            if no_mount {
                print_json(&json!({
                    "bootstrap": report,
                    "mounted": false,
                }));
            } else {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let mount = call_daemon(
                    &socket,
                    "project.mount",
                    json!({ "path": resolve_path(&path) }),
                )
                .await?;
                print_json(&json!({
                    "bootstrap": report,
                    "mount": mount,
                }));
                let has_failures = mount
                    .get("plugins")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter()
                            .any(|p| p.get("status").and_then(Value::as_str) != Some("active"))
                    });
                let missing_svcs = mount
                    .get("missing_required_services")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| !arr.is_empty());
                if has_failures || missing_svcs {
                    std::process::exit(1);
                }
            }
        }
        Commands::Down { path } => {
            ensure_daemon_running(&socket, cli.no_autostart).await?;
            let res = call_daemon(
                &socket,
                "project.unmount",
                json!({ "path": resolve_path(&path) }),
            )
            .await?;
            print_json(&res);
        }
        Commands::Commands { path } => {
            ensure_daemon_running(&socket, cli.no_autostart).await?;
            let res = call_daemon(
                &socket,
                "command.list",
                json!({ "path": resolve_path(&path) }),
            )
            .await?;
            print_json(&res);
        }
        Commands::Services { path } => {
            ensure_daemon_running(&socket, cli.no_autostart).await?;
            let res = call_daemon(
                &socket,
                "service.list",
                json!({ "path": resolve_path(&path) }),
            )
            .await?;
            print_json(&res);
        }
        Commands::Init {
            path,
            name,
            profile,
            no_mount,
        } => {
            std::fs::create_dir_all(&path)?;
            let mode = if no_mount {
                init::Mode::FilesOnly
            } else {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                init::Mode::Init
            };
            let setup = init::init_project_dir(&path, name.as_deref(), profile.as_deref(), mode)?;
            let detected = setup.profile;
            let manifest_path = setup.manifest.clone();
            if no_mount {
                print_json(&json!({
                    "profile": detected.as_str(),
                    "manifest": manifest_path.display().to_string(),
                    "mounted": false,
                }));
            } else {
                let path = path.canonicalize()?;
                let res = match setup.activate(&socket, &path).await? {
                    Some(mounted) => mounted,
                    None => call_daemon(&socket, "project.mount", json!({ "path": path })).await?,
                };
                print_json(&json!({
                    "profile": detected.as_str(),
                    "manifest": manifest_path.display().to_string(),
                    "mount": res,
                }));
            }
        }
        Commands::Status => {
            ensure_daemon_running(&socket, cli.no_autostart).await?;
            let res = call_daemon(&socket, "daemon.status", json!({})).await?;
            print_json(&res);
        }
        Commands::Mount { path } => {
            ensure_daemon_running(&socket, cli.no_autostart).await?;
            let res = call_daemon(
                &socket,
                "project.mount",
                json!({ "path": resolve_path(&path) }),
            )
            .await?;
            print_json(&res);
        }
        Commands::Unmount { path } => {
            ensure_daemon_running(&socket, cli.no_autostart).await?;
            let res = call_daemon(
                &socket,
                "project.unmount",
                json!({ "path": resolve_path(&path) }),
            )
            .await?;
            print_json(&res);
        }
        Commands::Run {
            command,
            args,
            path,
        } => {
            ensure_daemon_running(&socket, cli.no_autostart).await?;
            let parsed_args: Value = serde_json::from_str(&args)?;
            let res = call_daemon(
                &socket,
                "command.run",
                json!({
                    "path": resolve_path(&path),
                    "command": command,
                    "args": parsed_args,
                }),
            )
            .await?;
            print_json(&res);
        }
        Commands::Agent { action } => match action {
            AgentCommands::Start {
                objective,
                idempotency_key,
                require_approval,
                path,
            } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let mut params = json!({
                    "path": resolve_path(&path),
                    "objective": objective,
                    "require_approval": require_approval,
                });
                if let Some(key) = idempotency_key {
                    params["idempotency_key"] = json!(key);
                }
                let res = call_daemon(&socket, "agent.start", params).await?;
                print_json(&res);
            }
            AgentCommands::Approve { run_id, path } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "agent.approve",
                    json!({ "path": resolve_path(&path), "run_id": run_id }),
                )
                .await?;
                print_json(&res);
            }
            AgentCommands::Deny {
                run_id,
                reason,
                path,
            } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "agent.deny",
                    json!({ "path": resolve_path(&path), "run_id": run_id, "reason": reason }),
                )
                .await?;
                print_json(&res);
            }
            AgentCommands::Status { run_id, path } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "agent.status",
                    json!({ "path": resolve_path(&path), "run_id": run_id }),
                )
                .await?;
                print_json(&res);
            }
            AgentCommands::Result { run_id, path } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "agent.result",
                    json!({ "path": resolve_path(&path), "run_id": run_id }),
                )
                .await?;
                print_json(&res);
            }
            AgentCommands::Events {
                run_id,
                after_seq,
                path,
            } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "agent.events",
                    json!({
                        "path": resolve_path(&path),
                        "run_id": run_id,
                        "after_seq": after_seq,
                    }),
                )
                .await?;
                print_json(&res);
            }
            AgentCommands::Cancel { run_id, path } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "agent.cancel",
                    json!({ "path": resolve_path(&path), "run_id": run_id }),
                )
                .await?;
                print_json(&res);
            }
        },
        Commands::Shutdown => {
            let res = call_daemon(&socket, "daemon.shutdown", json!({})).await?;
            print_json(&res);
        }
        Commands::Plugin { action } => match action {
            PluginCommands::List { path } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "plugin.list",
                    json!({ "path": resolve_path(&path) }),
                )
                .await?;
                print_json(&res);
            }
            PluginCommands::Reload { plugin_id, path } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "plugin.reload",
                    json!({ "path": resolve_path(&path), "plugin_id": plugin_id }),
                )
                .await?;
                print_json(&res);
            }
            PluginCommands::Approve {
                plugin_id,
                capabilities,
                path,
            } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "plugin.approve",
                    json!({
                        "path": resolve_path(&path),
                        "plugin_id": plugin_id,
                        "capabilities": capabilities,
                    }),
                )
                .await?;
                print_json(&res);
            }
            PluginCommands::Rollback { plugin_id, path } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "plugin.rollback",
                    json!({ "path": resolve_path(&path), "plugin_id": plugin_id }),
                )
                .await?;
                print_json(&res);
            }
            PluginCommands::Inspect { plugin_id, path } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "plugin.inspect",
                    json!({ "path": resolve_path(&path), "plugin_id": plugin_id }),
                )
                .await?;
                print_json(&res);
            }
            PluginCommands::Mutate {
                plugin_id,
                files_json,
                path,
            } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let files: Value = serde_json::from_str(&files_json)?;
                let res = call_daemon(
                    &socket,
                    "plugin.mutate",
                    json!({
                        "path": resolve_path(&path),
                        "plugin_id": plugin_id,
                        "files": files,
                    }),
                )
                .await?;
                print_json(&res);
            }
            PluginCommands::Scaffold {
                dir,
                id,
                command,
                description,
            } => {
                scaffold_python_plugin(&dir, &id, &description, &command)?;
                println!("Scaffolded plugin '{id}' at {}", dir.display());
            }
            PluginCommands::Validate { dir } => {
                let report = validate_plugin_dir(&dir, &CapabilitySet::new()).await;
                print_json(&serde_json::to_value(&report)?);
                if !report.valid {
                    std::process::exit(1);
                }
            }
            PluginCommands::Contract => {
                print_json(&plugin_contract());
            }
        },
        Commands::Memory { action } => match action {
            MemoryCommands::Compact { limit, path } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "memory.compact",
                    json!({ "path": resolve_path(&path), "limit": limit }),
                )
                .await?;
                print_json(&res);
            }
            MemoryCommands::Search {
                query,
                mode,
                limit,
                path,
            } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "memory.search",
                    json!({
                        "path": resolve_path(&path),
                        "query": query,
                        "mode": mode,
                        "limit": limit,
                    }),
                )
                .await?;
                print_json(&res);
            }
        },
        Commands::Route { input } => {
            ensure_daemon_running(&socket, cli.no_autostart).await?;
            let res = call_daemon(&socket, "intel.route", json!({ "input": input })).await?;
            print_json(&res);
        }
        Commands::Trace { action } => match action {
            TraceCommands::Predict { input, path } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "trace.predict",
                    json!({ "path": resolve_path(&path), "input": input }),
                )
                .await?;
                print_json(&res);
            }
            TraceCommands::Feedback {
                trace_id,
                feedback,
                path,
            } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "trace.feedback",
                    json!({
                        "path": resolve_path(&path),
                        "trace_id": trace_id,
                        "feedback": feedback,
                    }),
                )
                .await?;
                print_json(&res);
            }
            TraceCommands::Export {
                output,
                limit,
                path,
            } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let mut params = json!({ "path": resolve_path(&path), "limit": limit });
                if let Some(out) = output {
                    params["output"] = json!(out.display().to_string());
                }
                let res = call_daemon(&socket, "trace.export", params).await?;
                print_json(&res);
            }
        },
        Commands::Rhythm { path } => {
            ensure_daemon_running(&socket, cli.no_autostart).await?;
            let res = call_daemon(
                &socket,
                "rhythm.summary",
                json!({ "path": resolve_path(&path) }),
            )
            .await?;
            print_json(&res);
        }
        Commands::Process { action } => match action {
            ProcessCommands::Start {
                name,
                program,
                args,
                path,
            } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "process.start",
                    json!({
                        "path": resolve_path(&path),
                        "name": name,
                        "program": program,
                        "args": args,
                    }),
                )
                .await?;
                print_json(&res);
            }
            ProcessCommands::Stop { name, path } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "process.stop",
                    json!({ "path": resolve_path(&path), "name": name }),
                )
                .await?;
                print_json(&res);
            }
            ProcessCommands::List { path } => {
                ensure_daemon_running(&socket, cli.no_autostart).await?;
                let res = call_daemon(
                    &socket,
                    "process.list",
                    json!({ "path": resolve_path(&path) }),
                )
                .await?;
                print_json(&res);
            }
        },
        Commands::Ui {
            path,
            port,
            ui_dir,
            standalone,
            open,
        } => {
            ensure_daemon_running(&socket, cli.no_autostart).await?;
            let resolved_path = resolve_path(&path);

            if !standalone {
                let mut params = json!({ "path": resolved_path });
                if let Some(p) = port {
                    params["bind"] = json!(format!("127.0.0.1:{p}"));
                }
                if let Some(ref dir) = ui_dir {
                    params["ui_dir"] = json!(resolve_path(dir));
                }
                let res = call_daemon(&socket, "api.start", params).await?;
                print_json(&res);
                if open
                    && let Some(url) = res.get("url").and_then(Value::as_str)
                {
                    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
                }
                return Ok(());
            }

            let manifest_web = bridle_plugin::ProjectManifest::load_from_dir(&path)
                .ok()
                .and_then(|(m, _)| m.surface.web);

            let resolved_ui_dir = if ui_dir.is_some() {
                ui_dir
            } else if let Some(ref web) = manifest_web
                && let Some(ref ui_plugin) = web.ui_plugin
                && let Ok(res) = call_daemon(
                    &socket,
                    "plugin.assets_dir",
                    json!({ "path": resolved_path, "plugin_id": ui_plugin }),
                )
                .await
            {
                res.get("assets_dir").and_then(Value::as_str).map(PathBuf::from)
            } else {
                None
            };

            let bind_addr = match port {
                Some(p) => format!("127.0.0.1:{p}"),
                None => manifest_web
                    .as_ref()
                    .map(|w| w.bind.clone())
                    .unwrap_or_else(|| "127.0.0.1:0".into()),
            };
            let should_open = open || manifest_web.as_ref().is_some_and(|w| w.open_browser);

            let handle = bridle_surface::start_surface(bridle_surface::SurfaceConfig {
                socket_path: socket,
                project_path: path,
                ui_dir: resolved_ui_dir,
                bind_addr,
                allow_non_loopback: false,
                auth_token: None,
            })
            .await?;
            println!(
                "BridleOS api.service running at {} (Ctrl+C to stop)",
                handle.url
            );
            if should_open {
                let _ = std::process::Command::new("xdg-open").arg(&handle.url).spawn();
            }
            let _ = tokio::signal::ctrl_c().await;
            handle.shutdown();
        }
    }

    Ok(())
}
