//! Pure domain logic: models, paths, hashing helpers, link parsing, and the
//! reconciliation engine. Nothing in this module performs network I/O, reads
//! the wall clock, or touches SQLite, so it can be unit-tested directly.

pub mod frontmatter;
pub mod hash;
pub mod links;
pub mod model;
pub mod path;
pub mod reconcile;
pub mod search;
pub mod state;
pub mod text;
pub mod time;
