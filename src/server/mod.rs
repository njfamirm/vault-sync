pub mod api;
pub mod blobs;
pub mod db;
pub mod mcp;

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use crate::error::{AppError, AppResult};
use crate::server::api::{AppState, DEFAULT_MAX_OPS_PER_BATCH};
use crate::server::blobs::BlobStore;
use crate::server::db::Database;

/// Provision/rotate the deployment bootstrap device from environment:
/// `VAULT_SYNC_BOOTSTRAP_TOKEN` (required to activate), optional
/// `VAULT_SYNC_VAULT_ID` (default `main`) and `VAULT_SYNC_BOOTSTRAP_DEVICE`
/// (default `bootstrap`). The raw token is never stored or logged.
pub fn apply_bootstrap_env(db: &Database) -> AppResult<Option<(String, String)>> {
    let Ok(token) = std::env::var("VAULT_SYNC_BOOTSTRAP_TOKEN") else {
        return Ok(None);
    };
    if token.is_empty() {
        return Ok(None);
    }
    let vault_id = std::env::var("VAULT_SYNC_VAULT_ID").unwrap_or_else(|_| "main".to_string());
    let device_name =
        std::env::var("VAULT_SYNC_BOOTSTRAP_DEVICE").unwrap_or_else(|_| "bootstrap".to_string());
    db.ensure_bootstrap_device(&vault_id, &device_name, &token)?;
    Ok(Some((vault_id, device_name)))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

/// Run the HTTP sync server until Ctrl-C/SIGTERM. Prints the bound address to
/// stdout (useful when binding port 0 in tests); no secrets are ever printed.
pub async fn serve(data_dir: PathBuf, bind: String, max_blob_bytes: usize) -> AppResult<()> {
    let db = Arc::new(Database::open(&data_dir)?);
    if let Some((vault_id, device_name)) = apply_bootstrap_env(&db)? {
        // Metadata only: never print or log the token.
        eprintln!("vault-sync bootstrap device '{device_name}' is active for vault '{vault_id}'");
    }
    let blobs = Arc::new(BlobStore::new(&data_dir)?);
    let state = AppState {
        db,
        blobs,
        max_blob_bytes,
        max_ops_per_batch: DEFAULT_MAX_OPS_PER_BATCH,
    };
    let app = api::router(state);
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .map_err(|err| AppError::msg(format!("failed to bind {bind}: {err}")))?;
    let addr = listener.local_addr()?;
    println!("listening on http://{addr}");
    let _ = std::io::stdout().flush();
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}
