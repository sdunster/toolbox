//! Helpers shared between integration-test binaries. Each `tests/*.rs` file is
//! its own crate, so anything reusable lives here and is pulled in with
//! `mod common;`.

pub mod access;
pub mod mcp;
