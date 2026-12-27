//! Frozen synthetic #329 cases. Expected answers and guard inputs are separate
//! from the two user messages supplied to each independently seeded session.
mod cases;
mod core;
pub mod observation;
mod runner;
mod seed;
pub use cases::{cases, metadata};
pub use runner::Batch;
pub use seed::seed;

#[cfg(test)]
mod tests;
