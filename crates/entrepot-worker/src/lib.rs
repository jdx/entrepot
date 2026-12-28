//! What runs on the worker machine: one process for each connection, and no
//! daemon. Processes coordinate through locks in entrepot's directory, which
//! the kernel releases however a process ends.

pub mod config;
mod disk;
mod housekeeping;
mod job;
mod link;
mod queue;
mod serve;
mod store;

pub use serve::serve;
