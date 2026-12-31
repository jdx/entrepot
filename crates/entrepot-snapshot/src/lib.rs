//! An exact snapshot of a Git worktree ([`take`]), and turning a copy on
//! another machine into it ([`apply`]).

#![cfg(unix)]

pub mod apply;
pub mod git;
pub mod objects;
pub mod take;
mod tree;

pub use apply::{Applied, BadContent, BadName, CopyDir, apply, usable_dir};
pub use objects::Objects;
pub use take::{Options, Snapshot, Unstable, take};
pub use tree::{remove_all, remove_unless_own};
