use std::path::PathBuf;

use clap::{Parser, Subcommand};

use vault_sync::client::cli;
use vault_sync::core::reconcile::SyncMode;
use vault_sync::error::AppResult;
use vault_sync::mcp::{self, McpOptions};
use vault_sync::server;

#[derive(Parser)]
#[command(
    name = "vault-sync",
    version,
    about = "Single-binary file sync hub (SQLite + content-addressed blobs) with native MCP"
)]
struct Cli {
    /// Vault directory for client commands.
    #[arg(long, global = true, default_value = ".")]
    vault: PathBuf,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize local sync metadata in the vault directory.
    Init,
    /// Save server URL, vault id, device token, and device label for this vault.
    Connect {
        #[arg(long)]
        url: String,
        #[arg(long)]
        token: String,
        #[arg(long = "vault-id")]
        vault_id: String,
        #[arg(long, default_value = "device")]
        device: String,
    },
    /// Push local changes and pull remote changes (offline-safe).
    Sync,
    /// Push local changes only; divergences are resolved without overwriting.
    Push,
    /// Pull remote changes only; local changes are left untouched.
    Pull,
    /// Show local state, pending outbox ops, and server reachability.
    Status,
    /// List server-side version history for a file.
    History { path: String },
    /// Restore a file from server history (latest version by default), then pull it.
    Restore {
        path: String,
        #[arg(long)]
        version: Option<i64>,
    },
    /// List deleted files (tombstones) on the server.
    Trash,
    /// Run the HTTP sync server.
    Serve {
        /// Server data directory (env: VAULT_SYNC_DATA_DIR).
        #[arg(long, env = "VAULT_SYNC_DATA_DIR")]
        data_dir: PathBuf,
        /// Listen address (env: VAULT_SYNC_BIND).
        #[arg(long, env = "VAULT_SYNC_BIND", default_value = "127.0.0.1:8787")]
        bind: String,
        /// Maximum accepted blob size in bytes (env: VAULT_SYNC_MAX_BLOB_BYTES).
        #[arg(
            long,
            env = "VAULT_SYNC_MAX_BLOB_BYTES",
            default_value_t = 64 * 1024 * 1024
        )]
        max_blob_bytes: usize,
    },
    /// Probe the HTTP hub's /healthz endpoint (for Docker healthchecks).
    Healthcheck {
        #[arg(
            long,
            env = "VAULT_SYNC_HEALTHCHECK_URL",
            default_value = "http://127.0.0.1:3102/healthz"
        )]
        url: String,
    },
    /// Run the native MCP server over stdio (newline-delimited JSON-RPC).
    Mcp {
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        token: Option<String>,
        #[arg(long = "vault-id")]
        vault_id: Option<String>,
        /// Read connection settings from <dir>/.vault-sync/config.json.
        #[arg(long)]
        vault_dir: Option<PathBuf>,
    },
    /// Local operator commands on the server data directory.
    Admin {
        #[command(subcommand)]
        command: AdminCommands,
    },
}

#[derive(Subcommand)]
enum AdminCommands {
    /// Create the data directory, database schema, vault, and first device token.
    Init {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long = "vault-id", default_value = "main")]
        vault_id: String,
        #[arg(long, default_value = "device")]
        device: String,
    },
    /// Create an additional device token for a vault.
    DeviceAdd {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long = "vault-id")]
        vault_id: String,
        #[arg(long)]
        name: String,
    },
    /// Revoke a device token.
    DeviceRevoke {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long = "device-id")]
        device_id: String,
    },
    /// List devices (token hashes are never shown).
    DeviceList {
        #[arg(long)]
        data_dir: PathBuf,
        #[arg(long = "vault-id")]
        vault_id: Option<String>,
    },
}

fn run(cli: Cli) -> AppResult<()> {
    match cli.command {
        Commands::Init => cli::cmd_init(&cli.vault),
        Commands::Connect {
            url,
            token,
            vault_id,
            device,
        } => cli::cmd_connect(&cli.vault, &url, &token, &vault_id, &device),
        Commands::Sync => cli::cmd_sync(&cli.vault, SyncMode::Both),
        Commands::Push => cli::cmd_sync(&cli.vault, SyncMode::Push),
        Commands::Pull => cli::cmd_sync(&cli.vault, SyncMode::Pull),
        Commands::Status => cli::cmd_status(&cli.vault),
        Commands::History { path } => cli::cmd_history(&cli.vault, &path),
        Commands::Restore { path, version } => cli::cmd_restore(&cli.vault, &path, version),
        Commands::Trash => cli::cmd_trash(&cli.vault),
        Commands::Serve {
            data_dir,
            bind,
            max_blob_bytes,
        } => {
            if max_blob_bytes == 0 {
                return Err(vault_sync::error::AppError::msg(
                    "max-bytes must be greater than zero",
                ));
            }
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            runtime.block_on(server::serve(data_dir, bind, max_blob_bytes))
        }
        Commands::Healthcheck { url } => cli::cmd_healthcheck(&url),
        Commands::Mcp {
            url,
            token,
            vault_id,
            vault_dir,
        } => mcp::run_stdio(McpOptions {
            url,
            token,
            vault_id,
            vault_dir,
        }),
        Commands::Admin { command } => match command {
            AdminCommands::Init {
                data_dir,
                vault_id,
                device,
            } => cli::cmd_admin_init(&data_dir, &vault_id, &device),
            AdminCommands::DeviceAdd {
                data_dir,
                vault_id,
                name,
            } => cli::cmd_admin_device_add(&data_dir, &vault_id, &name),
            AdminCommands::DeviceRevoke {
                data_dir,
                device_id,
            } => cli::cmd_admin_device_revoke(&data_dir, &device_id),
            AdminCommands::DeviceList { data_dir, vault_id } => {
                cli::cmd_admin_device_list(&data_dir, vault_id.as_deref())
            }
        },
    }
}

fn main() {
    let cli = Cli::parse();
    if let Err(err) = run(cli) {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}
