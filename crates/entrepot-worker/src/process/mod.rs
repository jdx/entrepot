//! Finding every process of a run, and ending them.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as system;
#[cfg(target_os = "macos")]
pub use macos::sysctl;

#[cfg(not(target_os = "macos"))]
mod linux;
#[cfg(not(target_os = "macos"))]
use linux as system;

pub use system::{adopt_orphans, forget, processes, watch};

/// In the environment of everything a run starts, to find it again.
pub const MARKER: &str = "ENTREPOT_JOB";

/// What the system says about a process.
#[derive(Debug, Clone, Copy)]
struct Process {
    pid: libc::pid_t,
    /// What `parent` of its children is.
    key: u64,
    parent: u64,
    session: libc::pid_t,
    /// With the number, this tells a process from a later one that has the same
    /// number.
    started: u64,
    /// It runs none of its own code any more, after a `SIGSTOP`.
    halted: bool,
    dead: bool,
}

/// The processes of a run: those with its marker, those in their sessions, and
/// all descendants, since programs may clear the environment.
///
/// `known` are the keys of processes that belong to it although nothing else
/// may tell. They may have ended.
fn family(known: &HashSet<u64>, marked: impl Fn(libc::pid_t) -> bool) -> Vec<Process> {
    let own = system::own();
    let mut others = HashMap::new();
    let mut found = HashMap::new();
    for pid in system::list() {
        let Some(process) = system::look(pid) else {
            continue;
        };
        if process.dead || process.key == own.key {
            continue;
        }
        if known.contains(&process.key) || marked(pid) {
            found.insert(process.key, process);
        } else {
            others.insert(process.key, process);
        }
    }
    let sessions: HashSet<_> = found
        .values()
        .map(|process| process.session)
        // Git, started by this process itself, is in the same one.
        .filter(|session| *session != own.session)
        .collect();
    loop {
        let more: Vec<_> = others
            .extract_if(|_, process| {
                sessions.contains(&process.session)
                    || process.parent == own.key
                    || known.contains(&process.parent)
                    || found.contains_key(&process.parent)
            })
            .collect();
        if more.is_empty() {
            return found.into_values().collect();
        }
        found.extend(more);
    }
}

/// Kill all of a run's processes, including any they start meanwhile. Gives up
/// on one that the kernel can't end, such as one waiting for a broken disk.
pub fn kill_all(id: &str) {
    // SAFETY: no memory is involved.
    let send = |pid, signal| unsafe { libc::kill(pid, signal) };
    let start = Instant::now();
    // Those that were told to stop, with their start. One of them can have
    // started another program since it was found, so that nothing tells any more
    // that it belongs to the run.
    let mut told = HashMap::new();
    let (mut any, mut empty) = (false, 0);
    while start.elapsed() < Duration::from_secs(5) {
        // Stop all of them first. Else a shell whose program is killed before it
        // would go on with the next line of its script.
        let mut running = false;
        let found = processes(id);
        for &pid in &found {
            if let Some(process) = system::look(pid)
                && told.insert(pid, process.started) != Some(process.started)
            {
                send(pid, libc::SIGSTOP);
                running = true;
            }
        }
        told.retain(|pid, started| {
            let now = system::look(*pid).filter(|now| now.started == *started && !now.dead);
            running |= now.as_ref().is_some_and(|now| !now.halted);
            now.is_some()
        });
        if told.is_empty() && found.is_empty() {
            // One look can miss a process that is just starting another program,
            // or that ended after it had started the next one. So where there
            // were some, it takes several.
            empty += 1;
            if !any || empty == 4 {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        (any, empty) = (true, 0);
        if running && start.elapsed() < Duration::from_secs(1) {
            // It takes a moment, and they may have started others before that.
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        for (pid, started) in &told {
            // Its number may have gone to another process meanwhile.
            if system::look(*pid).is_some_and(|now| now.started == *started) {
                send(*pid, libc::SIGKILL);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
