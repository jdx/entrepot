//! What runs where the command was typed: taking the snapshot, sending it to
//! the worker and passing everything back.

#![cfg(unix)]

pub mod config;
mod environment;
mod hold;
mod identity;
mod pick;
mod progress;
mod run;
mod ssh;

pub use hold::{HoldOptions, hold};
pub use pick::run_on_any;
pub use run::{RunOptions, clean, failure_code, run, say, set_not_started};

/// The exit code when entrepot itself failed, so the command has no result.
/// `docker run`, `env` and `timeout` use the same one.
pub const FAILED: i32 = 125;
