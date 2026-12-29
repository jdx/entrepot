//! Linux: `/proc` tells all, and orphans become children of the worker.

use super::{MARKER, Process};
use std::collections::HashSet;
use std::fs;

/// Become the parent of processes whose own parent ends, so that [`processes`]
/// finds them.
pub fn adopt_orphans() {
    // SAFETY: this only sets a flag of the current process.
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
    }
}

/// Nothing has to be noted while a run goes on.
pub fn watch(_id: &str) {}

pub fn forget(_id: &str) {}

/// Every process of a run.
pub fn processes(id: &str) -> Vec<libc::pid_t> {
    let marker = format!("{MARKER}={id}");
    let marked = |pid| {
        let environ = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        environ.split(|b| *b == 0).any(|v| v == marker.as_bytes())
    };
    let found = super::family(&HashSet::new(), marked);
    found.into_iter().map(|process| process.pid).collect()
}

pub(super) fn own() -> Process {
    let pid = std::process::id() as libc::pid_t;
    look(pid).unwrap_or(Process {
        pid,
        key: pid as u64,
        parent: 0,
        session: 0,
        started: 0,
        halted: false,
        dead: false,
    })
}

/// The newest first. They may end, and start others, before all have been
/// looked at.
pub(super) fn list() -> Vec<libc::pid_t> {
    let entries = fs::read_dir("/proc").into_iter().flatten().flatten();
    let mut pids: Vec<libc::pid_t> = entries
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect();
    pids.sort_unstable_by(|a, b| b.cmp(a));
    pids
}

/// From `/proc/<pid>/stat`.
pub(super) fn look(pid: libc::pid_t) -> Option<Process> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name before it is in parentheses and can contain anything.
    let mut fields = stat[stat.rfind(')')? + 1..].split_whitespace();
    let state = fields.next()?.chars().next()?;
    let dead = matches!(state, 'Z' | 'X');
    Some(Process {
        pid,
        key: pid as u64,
        parent: fields.next()?.parse().ok()?,
        session: fields.nth(1)?.parse().ok()?,
        started: fields.nth(15)?.parse().ok()?,
        // `D` waits in the kernel, and stops before it gets back out of it.
        halted: matches!(state, 'T' | 't' | 'D') || dead,
        dead,
    })
}
