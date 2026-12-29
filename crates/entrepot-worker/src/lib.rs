//! What runs on the worker machine: one process for each connection, and no
//! daemon. Processes coordinate through locks in entrepot's directory, which
//! the kernel releases however a process ends.

pub mod config;
mod disk;
mod growth;
mod housekeeping;
mod job;
mod link;
mod process;
mod queue;
mod serve;
mod store;
mod unexplained;

pub use job::launch;
pub use serve::serve;
