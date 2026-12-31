//! EverNook's local ledger. Host permissions are checked for every operation.

mod domain;
pub mod lexical;
pub mod migrations;
pub use domain::*;
pub use migrations::{
    CURRENT_SCHEMA_VERSION, MIN_SCHEMA_VERSION, catalog_prune_floor, prune_catalog_changes,
};

mod ledger;
mod paths;
mod pool;
pub use ledger::*;
pub use paths::*;
pub use pool::DEFAULT_POOL_READERS;

mod capture;
mod removal;
mod stream;
mod vault;
pub use capture::capture_local;
pub use removal::*;
pub use stream::stream_safe_prefix;

mod snapshots;
pub use snapshots::{backup, backup_readonly, restore};
