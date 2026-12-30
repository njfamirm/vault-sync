pub mod api;
pub mod blobs;
pub mod db;

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use crate::error::{AppError, AppResult};
use crate::server::api::{AppState, DEFAULT_MAX_OPS_PER_BATCH};
use crate::server::blobs::BlobStore;
use crate::server::db::Database;

/// Run the HTTP sync server until Ctrl-C. Prints the bound address to stdout
/// (useful when binding port 0 in tests); no secrets are ever printed.
pub async fn serve(data_dir: PathBuf, bind: String, max_blob_bytes: usize) -> AppResult<()> {
    let db = Arc::new(Database::open(&data_dir)?);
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
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
