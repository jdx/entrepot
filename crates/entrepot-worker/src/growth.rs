//! How much disk space a run adds: a guess beforehand, so that it can be
//! reserved, and a limit while it runs.

use crate::config::Config;
use crate::disk;
use crate::queue::Ticket;
use crate::store::{Copy, ProjectDir};
use entrepot_core::size::Size;
use entrepot_core::write_atomic;
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

const PAUSE: Duration = if cfg!(debug_assertions) {
    Duration::from_millis(100)
} else {
    Duration::from_secs(2)
};

/// What a run of this project is likely to add, going by the earlier ones.
pub fn expected(project: &ProjectDir, config: &Config) -> u64 {
    let limit = config.max_run_size;
    match earlier(project) {
        // Some more, since the next one may do more.
        Some(most) => (most + most / 2).clamp(limit / 20, limit),
        None => limit / 5,
    }
}

fn earlier(project: &ProjectDir) -> Option<u64> {
    fs::read_to_string(project.dir.join("growth"))
        .ok()?
        .parse()
        .ok()
}

/// What a run has added so far. Measuring takes a while in a large copy, so it
/// happens on the side and pauses for much longer than it took.
pub struct Growth<'a> {
    ticket: &'a Ticket,
    dirs: [PathBuf; 2],
    reserved: u64,
    limit: u64,
    /// The size at the start. If that isn't known, the first one measured,
    /// which makes the growth too small rather than too large.
    before: Option<u64>,
    most: u64,
    next: Instant,
    measuring: Option<(Instant, Receiver<u64>)>,
}

impl<'a> Growth<'a> {
    pub fn new(
        ticket: &'a Ticket,
        copy: &Copy,
        tmp: PathBuf,
        before: Option<u64>,
        reserved: u64,
        config: &Config,
    ) -> Self {
        Self {
            ticket,
            dirs: [copy.dir.clone(), tmp],
            reserved,
            limit: config.max_run_size,
            before,
            most: 0,
            next: Instant::now() + PAUSE,
            measuring: None,
        }
    }

    /// Call this often. Returns why the run has to be stopped.
    pub fn check(&mut self) -> Option<String> {
        let Some((begin, measured)) = &self.measuring else {
            if Instant::now() >= self.next {
                let (tx, rx) = mpsc::channel();
                let dirs = self.dirs.clone();
                std::thread::spawn(move || tx.send(dirs.iter().map(|d| disk::usage(d)).sum()));
                self.measuring = Some((Instant::now(), rx));
            }
            return None;
        };
        let size = match measured.try_recv() {
            Ok(size) => size,
            Err(TryRecvError::Empty) => return None,
            // It failed, and 0 would make everything that is there look new.
            Err(TryRecvError::Disconnected) => {
                self.measuring = None;
                self.next = Instant::now() + PAUSE;
                return None;
            }
        };
        self.next = Instant::now() + PAUSE.max(begin.elapsed() * 20);
        self.measuring = None;
        let added = self.add(size);
        // Only an estimate for others, so not worth failing for.
        let _ = self
            .ticket
            .still_reserved(self.reserved.saturating_sub(added));
        (added > self.limit).then(|| {
            format!(
                "the command was stopped because it had added {} to the worker's disk, and one run may add {} (`max_run_size` in worker.toml there)",
                Size(added),
                Size(self.limit)
            )
        })
    }

    fn add(&mut self, size: u64) -> u64 {
        let added = size.saturating_sub(*self.before.get_or_insert(size));
        self.most = self.most.max(added);
        added
    }

    /// Remember for next time what the run added. Older runs count for less and
    /// less.
    pub fn finish(mut self, project: &ProjectDir, copy: &Copy) {
        self.add(copy.size());
        let earlier = earlier(project).unwrap_or(0);
        let most = self.most.max(earlier - earlier / 20);
        let _ = write_atomic(&project.dir.join("growth"), most.to_string().as_bytes());
    }
}
