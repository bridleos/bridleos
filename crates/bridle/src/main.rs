use std::path::PathBuf;

use bridle_core::CapabilitySet;
use bridle_plugin::{plugin_contract, scaffold_python_plugin, validate_plugin_dir};
use bridle_rpc::{call_daemon, default_socket_path};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

#[derive(Debug, Parser)]
#[command(name = "bridle", about = "Thin CLI client for the Bridle daemon")]
struct Cli {
    /// Unix socket path for bridled.
    #[arg(long, global = true)]
    socket: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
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
    /// Gracefully shut down bridled.
    Shutdown,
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

fn resolve_path(p: &PathBuf) -> String {
    std::fs::canonicalize(p)
        .unwrap_or_else(|_| p.clone())
        .display()
        .to_string()
}

fn print_json(val: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string())
    );
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let socket = cli.socket.unwrap_or_else(default_socket_path);

    match cli.command {
        Commands::Status => {
            let res = call_daemon(&socket, "daemon.status", json!({})).await?;
            print_json(&res);
        }
        Commands::Mount { path } => {
            let res = call_daemon(&socket, "project.mount", json!({ "path": resolve_path(&path) }))
                .await?;
            print_json(&res);
        }
        Commands::Unmount { path } => {
            let res =
                call_daemon(&socket, "project.unmount", json!({ "path": resolve_path(&path) }))
                    .await?;
            print_json(&res);
        }
        Commands::Run {
            command,
            args,
            path,
        } => {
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
        Commands::Shutdown => {
            let res = call_daemon(&socket, "daemon.shutdown", json!({})).await?;
            print_json(&res);
        }
        Commands::Plugin { action } => match action {
            PluginCommands::List { path } => {
                let res =
                    call_daemon(&socket, "plugin.list", json!({ "path": resolve_path(&path) }))
                        .await?;
                print_json(&res);
            }
            PluginCommands::Reload { plugin_id, path } => {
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
                let res = call_daemon(
                    &socket,
                    "plugin.rollback",
                    json!({ "path": resolve_path(&path), "plugin_id": plugin_id }),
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
    }

    Ok(())
}
