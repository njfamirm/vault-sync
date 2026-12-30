use std::time::{SystemTime, UNIX_EPOCH};

/// Wall-clock helper kept outside the pure core engine.
pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
