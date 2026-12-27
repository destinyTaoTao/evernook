//! Loopback transport and host adapters.
mod agent;
mod cli;
mod connections;
mod mcp;
mod rpc;
mod wire;

pub use agent::{Agent, profiles};
pub use cli::run_cli;
pub use connections::{DSH_TRIAL_GUARD, connect, dsh_trial_config};
pub use mcp::serve_stdio;
pub use rpc::{Client, Server, serve};
