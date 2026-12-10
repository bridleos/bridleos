use std::path::PathBuf;

use bridle_rpc::{default_global_db_path, default_socket_path};
use bridled::server::{Daemon, serve};
use clap::Parser;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "bridled", about = "Headless Bridle microkernel daemon")]
struct Args {
    /// Unix socket path to bind.
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Path to global libSQL database.
    #[arg(long)]
    global_db: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("info".parse()?))
        .init();

    let args = Args::parse();
    let socket = args.socket.unwrap_or_else(default_socket_path);
    let global_db = args.global_db.unwrap_or_else(default_global_db_path);

    let daemon = Daemon::new(&global_db).await?;
    let daemon_for_ctrlc = daemon.clone();

    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = daemon_for_ctrlc
                .handle_request(bridle_rpc::RpcRequest::new(
                    0,
                    "daemon.shutdown",
                    serde_json::json!({}),
                ))
                .await;
        }
    });

    serve(daemon, socket).await?;
    Ok(())
}
