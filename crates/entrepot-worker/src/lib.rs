//! What runs on the worker machine: one process for each connection, and no
//! daemon. Processes coordinate through locks in entrepot's directory, which
//! the kernel releases however a process ends.
//!
//! None of that works on Windows. There, this is only what `entrepot health` needs.

#[cfg(unix)]
pub mod config;
#[cfg(unix)]
pub mod disk;
#[cfg(unix)]
mod growth;
#[cfg(unix)]
mod housekeeping;
#[cfg(unix)]
mod job;
#[cfg(unix)]
mod link;
pub mod machine;
#[cfg(unix)]
mod mise;
#[cfg(unix)]
mod process;
#[cfg(unix)]
mod queue;
#[cfg(unix)]
mod serve;
pub mod space;
#[cfg(unix)]
mod store;
#[cfg(unix)]
mod unexplained;

#[cfg(unix)]
pub use job::launch;
#[cfg(unix)]
pub use serve::serve;
