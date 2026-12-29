//! How much disk space a run adds: a guess beforehand, so that it can be
//! reserved, and a limit while it runs.

use crate::config::Config;
use crate::disk::{Contents, Incomplete, Measured, Walk};
use crate::queue::Ticket;
use crate::store::{Copy, ProjectDir};
use entrepot_core::size::Size;
use entrepot_core::write_atomic;
use jdx_err::Result;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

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

/// Measures on the side, until this is dropped.
struct Measuring {
    begin: Instant,
    result: Receiver<Measured>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Measuring {
    fn start(dirs: [PathBuf; 2], walk: Walk) -> Self {
        let (tx, result) = mpsc::channel();
        let stop = walk.stop.clone();
        let thread = std::thread::spawn(move || {
            let _ = tx.send(walk.measure(&dirs));
        });
        Self {
            begin: Instant::now(),
            result,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Measuring {
    /// Waits until directories that were opened are closed again. This process
    /// may end right after it.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// What a run has added so far. Measuring takes a while in a large copy, so it
/// happens on the side and pauses for much longer than it took.
pub struct Growth<'a> {
    ticket: &'a Ticket,
    dirs: [PathBuf; 2],
    reserved: u64,
    limit: u64,
    /// The size at the start, once it is known. 0 for a new copy, so that all of
    /// it counts.
    before: Option<u64>,
    /// Set if `before` is too small. What it lacks must not look new when the
    /// command moves it to where it can be seen.
    incomplete: Option<Arc<Incomplete>>,
    most: u64,
    next: Instant,
    measuring: Option<Measuring>,
    /// What was in the directories, for those that the command closes.
    contents: Contents,
}

impl<'a> Growth<'a> {
    pub fn new(
        ticket: &'a Ticket,
        copy: &Copy,
        tmp: PathBuf,
        new: bool,
        reserved: u64,
        config: &Config,
    ) -> Self {
        Self {
            ticket,
            dirs: [copy.dir.clone(), tmp],
            reserved,
            limit: config.max_run_size,
            before: new.then_some(0),
            incomplete: None,
            most: 0,
            next: Instant::now() + PAUSE,
            measuring: None,
            contents: Contents::new(),
        }
    }

    /// Call this when the copy is ready, before the command starts. A copy that
    /// was there before is measured now: what the command writes before that
    /// wouldn't count, and earlier the update may still delete much. It takes
    /// about 0.2 seconds for 100,000 files. Closed directories count too, since the
    /// command may open them.
    pub fn ready(&mut self, check: impl Fn() -> Result<()>) -> Result<()> {
        if self.before.is_some() {
            return Ok(());
        }
        let begin = SystemTime::now();
        let measuring = Measuring::start(self.dirs.clone(), Walk::opening());
        loop {
            match measuring.result.recv_timeout(Duration::from_millis(50)) {
                Ok(measured) => {
                    self.before = Some(measured.bytes);
                    self.contents = measured.contents;
                    let counted = measured.counted;
                    self.incomplete = measured
                        .partial
                        .then(|| Arc::new(Incomplete { begin, counted }));
                }
                Err(RecvTimeoutError::Timeout) => {
                    check()?;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => {}
            }
            return Ok(());
        }
    }

    /// Call this often. Returns why the run has to be stopped.
    pub fn check(&mut self) -> Option<String> {
        let Some(measuring) = &self.measuring else {
            if Instant::now() >= self.next {
                let mut walk = Walk::knowing(std::mem::take(&mut self.contents));
                walk.earlier = self.incomplete.clone();
                self.measuring = Some(Measuring::start(self.dirs.clone(), walk));
            }
            return None;
        };
        let size = match measuring.result.try_recv() {
            Ok(measured) => {
                self.contents = measured.contents;
                measured.bytes
            }
            Err(TryRecvError::Empty) => return None,
            // It failed, and 0 would make everything that is there look new.
            Err(TryRecvError::Disconnected) => {
                self.measuring = None;
                self.next = Instant::now() + PAUSE;
                return None;
            }
        };
        self.next = Instant::now() + PAUSE.max(measuring.begin.elapsed() * 20);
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
        if self.incomplete.is_none() {
            self.add(copy.size());
        }
        let earlier = earlier(project).unwrap_or(0);
        let most = self.most.max(earlier - earlier / 20);
        let _ = write_atomic(&project.dir.join("growth"), most.to_string().as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn directories_are_closed_again_when_measuring_is_given_up() {
        let dir = tempfile::tempdir().unwrap();
        let closed = dir.path().join("closed");
        fs::create_dir(&closed).unwrap();
        for i in 0..5000 {
            fs::write(closed.join(i.to_string()), "").unwrap();
        }
        let set = |mode| fs::set_permissions(&closed, fs::Permissions::from_mode(mode));
        let mode = || fs::metadata(&closed).unwrap().permissions().mode() & 0o777;
        let mut caught = false;
        for _ in 0..100 {
            set(0).unwrap();
            let dirs = [dir.path().to_owned(), dir.path().join("missing")];
            let measuring = Measuring::start(dirs, Walk::opening());
            while mode() == 0 && !measuring.thread.as_ref().unwrap().is_finished() {}
            caught |= mode() != 0;
            drop(measuring);
            assert_eq!(mode(), 0);
        }
        assert!(caught);
        set(0o700).unwrap();
    }
}
