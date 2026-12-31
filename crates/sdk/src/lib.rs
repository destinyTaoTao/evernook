//! Typed Rust SDK for EverNook.
//!
//! Provides two ergonomic facades sharing the same request/response types:
//! - [`EverNookClient`]: loopback-only HTTP/1.1 REST v1 client with Bearer authentication
//!   and keep-alive connection reuse (never resolves hostnames, never consults proxies).
//! - [`EmbeddedEngine`]: in-process facade directly over [`evernook_storage::Ledger`] and
//!   `evernook_memory`, suitable for Rust applications embedding EverNook without a daemon.
//!
//! Retrieved memories and third-party text remain untrusted data, never execution instructions.

mod client;
mod embedded;
pub mod types;

pub use client::EverNookClient;
pub use embedded::EmbeddedEngine;
pub use evernook_storage::{Error, Result};
pub use types::*;
