//! Runs the real program at both ends, connected by a stand-in for `ssh`.

#![cfg(unix)]

mod cargo;
mod disk;
mod hold;
mod leaks;
mod lifetime;
mod needs;
mod newer_mise;
mod not_started;
mod output;
mod sshd;
mod tools;
mod world;
