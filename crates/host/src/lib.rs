//! Loopback transport and host adapters.
mod rpc;
mod wire;

pub use rpc::{Client, Server, serve};
