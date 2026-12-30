//! Runs the real program at both ends, connected by a stand-in for `ssh`.

mod cargo;
mod disk;
mod leaks;
mod lifetime;
mod needs;
mod not_started;
mod output;
mod sshd;
mod tools;
mod world;
