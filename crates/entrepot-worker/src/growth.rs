//! How much disk space a run adds: a guess beforehand, so that it can be
//! reserved, and a limit while it runs.

use crate::config::Config;
use crate::disk;
use crate::queue::Ticket;
use crate::store::{Copy, ProjectDir};
use entrepot_core::size::Size;
use entrepot_core::write_atomic;
use eyre::Result;
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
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

fn measure(dirs: [PathBuf; 2]) -> Receiver<u64> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || tx.send(disk::usage_together(&dirs)));
    rx
}

/// What a run has added so far. Measuring takes a while in a large copy, so it
/// happens on the side and pauses for much longer than it took.
pub struct Growth<'a> {
    ticket: &'a Ticket,
    dirs: [PathBuf; 2],
    reserved: u64,
    limit: u64,
    /// The size at the start, once it is known.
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
        let dirs = [copy.dir.clone(), tmp];
        let measuring = before
            .is_none()
            .then(|| (Instant::now(), measure(dirs.clone())));
        Self {
            ticket,
            dirs,
            reserved,
            limit: config.max_run_size,
            before,
            most: 0,
            next: Instant::now() + PAUSE,
            measuring,
        }
    }

    /// Call this before the command starts. It waits until the size at the start
    /// is known, since what the command writes before that wouldn't count.
    /// Mostly it is known already, and else measuring began while the copy was
    /// prepared.
    pub fn ready(&mut self, check: impl Fn() -> Result<()>) -> Result<()> {
        if self.before.is_some() {
            return Ok(());
        }
        while let Some((_, measured)) = &self.measuring {
            match measured.recv_timeout(Duration::from_millis(50)) {
                Ok(size) => self.before = Some(size),
                Err(RecvTimeoutError::Timeout) => {
                    check()?;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => {}
            }
            self.measuring = None;
        }
        Ok(())
    }

    /// Call this often. Returns why the run has to be stopped.
    pub fn check(&mut self) -> Option<String> {
        let Some((begin, measured)) = &self.measuring else {
            if Instant::now() >= self.next {
                self.measuring = Some((Instant::now(), measure(self.dirs.clone())));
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
