//! Loopback transport and host adapters.
pub mod adapters;
mod agent;
mod cli;
mod connections;
mod dsh;
mod dsh_sync;
mod headless;
mod maneki;
mod mcp;
mod rpc;
mod server;
mod wire;

pub use agent::{Agent, profiles};
pub use cli::{Options, run_cli, run_mcp};
pub use connections::{DSH_TRIAL_GUARD, connect, dsh_trial_config};
pub use dsh::{run_turn, turn_prompt};
pub use dsh_sync::{DshFollower, follow_dsh, sync_session};
pub use headless::{HeadlessReply, dsh_command, execute_dsh, run_headless};
pub use maneki::say;
pub use mcp::serve_stdio;
pub use rpc::{Client, Server, serve};
