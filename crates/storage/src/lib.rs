//! EverNook's local ledger. Host permissions are checked for every operation.

mod domain;
pub mod lexical;
pub use domain::*;

mod ledger;
mod paths;
pub use ledger::*;
pub use paths::*;

mod capture;
mod removal;
mod stream;
mod vault;
pub use capture::capture_local;
pub use removal::*;
pub use stream::stream_safe_prefix;

mod snapshots;
pub use snapshots::{backup, restore};
