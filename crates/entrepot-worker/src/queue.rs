//! Who runs next. Each run has a ticket: a file that its process keeps locked,
//! so the ticket of a process that died is recognised and cleaned up.

use crate::config::Config;
use crate::disk::Space;
use crate::job;
use crate::machine;
use crate::store::{Lock, Store};
use entrepot_core::size::Size;
use jdx_err::Result;
use std::fs::{self, File};
use std::io;
use std::ops::Range;
use std::os::unix::fs::FileExt as _;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct Ticket {
    store: Store,
    pub job: String,
    number: u64,
    path: PathBuf,
    /// Keeps the ticket's lock.
    _lock: Lock,
}

/// Tickets that go first have numbers below this.
const USUAL: u64 = 1 << 32;

const WAITING: &str = "waiting";
const RUNNING: &str = "running";
const ENDED: &str = "ended";

/// Whether a run may start.
#[derive(Debug, PartialEq, Eq)]
pub enum Turn {
    Start,
    /// Not yet, and why.
    Wait(String),
    /// This much has to be free on the disk, and isn't.
    NeedsSpace {
        wanted: u64,
        /// Another run may give some back when it ends.
        others_running: bool,
    },
}

impl Ticket {
    pub fn take(store: &Store) -> Result<Self> {
        Self::take_from(store, USUAL..u64::MAX)
    }

    /// One that comes before all that [`Ticket::take`] gives, but after others
    /// like it.
    pub fn take_first(store: &Store) -> Result<Self> {
        Self::take_from(store, 0..USUAL)
    }

    fn take_from(store: &Store, numbers: Range<u64>) -> Result<Self> {
        let _queue = Lock::exclusive(&store.lock_path("queue"))?;
        // Clears the tickets of dead processes as well.
        let number = others(store, None)?
            .iter()
            .map(|other| other.number)
            .filter(|number| numbers.contains(number))
            .max()
            .map_or(numbers.start, |last| last + 1);
        let mut random = [0; 5];
        std::io::Read::read_exact(&mut File::open("/dev/urandom")?, &mut random)?;
        let job: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let path = store.root.join("queue").join(format!("{number:020}-{job}"));
        let lock = Lock::exclusive(&path)?;
        write(&path, WAITING, 0)?;
        Ok(Self {
            store: store.clone(),
            job,
            number,
            path,
            _lock: lock,
        })
    }

    /// Start if it's this run's turn and `reserve` bytes fit on the disk, next to
    /// what the other runs have reserved and not used yet.
    pub fn try_start(&self, config: &Config, reserve: u64) -> Result<Turn> {
        let _queue = Lock::exclusive(&self.store.lock_path("queue"))?;
        let others = others(&self.store, Some(&self.path))?;
        if let Some(reason) = self.has_to_wait(config, &others) {
            return Ok(Turn::Wait(reason));
        }
        if let Some(free) = machine::memory().map(|memory| memory.available)
            && free < config.min_free_memory
        {
            return Ok(Turn::Wait(format!(
                "waiting for memory ({} available, {} needed)",
                Size(free),
                Size(config.min_free_memory)
            )));
        }
        let reserved: u64 = others
            .iter()
            .filter(|t| t.state == RUNNING)
            .map(|t| t.reserved)
            .sum();
        let wanted = config
            .min_free
            .saturating_add(reserved)
            .saturating_add(reserve);
        if Space::of(&self.store.root)?.below(wanted) {
            return Ok(Turn::NeedsSpace {
                wanted,
                others_running: others.iter().any(|t| t.state == RUNNING),
            });
        }
        write(&self.path, RUNNING, reserve)?;
        Ok(Turn::Start)
    }

    /// Take the slot if it's this one's turn, whatever else is short. Returns why
    /// not.
    pub fn try_hold(&self, config: &Config) -> Result<Option<String>> {
        let _queue = Lock::exclusive(&self.store.lock_path("queue"))?;
        let others = others(&self.store, Some(&self.path))?;
        let reason = self.has_to_wait(config, &others);
        if reason.is_none() {
            write(&self.path, RUNNING, 0)?;
        }
        Ok(reason)
    }

    /// Why it isn't this one's turn, if so.
    fn has_to_wait(&self, config: &Config, others: &[Other]) -> Option<String> {
        let running = others.iter().filter(|t| t.state == RUNNING).count();
        let ahead = others
            .iter()
            .filter(|t| t.state == WAITING && t.number < self.number)
            .count();
        // Not only when all slots are taken: a run that waits for space would
        // wait forever if smaller ones kept starting before it.
        (ahead > 0 || running >= config.max_jobs).then(|| match ahead {
            0 => format!("waiting for a free slot ({running} running)"),
            _ => format!("waiting for its turn ({running} running, {ahead} ahead)"),
        })
    }

    /// Say how much of the reservation is still to come. What was used already
    /// is missing from the free space anyway.
    pub fn still_reserved(&self, bytes: u64) -> io::Result<()> {
        let _queue = Lock::exclusive(&self.store.lock_path("queue"))?;
        write(&self.path, RUNNING, bytes)
    }

    /// Give up the slot. The ticket stays until all of the run's processes are gone.
    pub fn ended(&self) -> Result<()> {
        Ok(write(&self.path, ENDED, 0)?)
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

struct Other {
    number: u64,
    state: String,
    reserved: u64,
}

/// Every state is as long as any other, so that changing it needs no space: a
/// disk may be full.
fn write(ticket: &Path, state: &str, reserved: u64) -> io::Result<()> {
    let text = format!("{state:<8}{reserved:>20}");
    File::options()
        .write(true)
        .open(ticket)?
        .write_all_at(text.as_bytes(), 0)
}

fn open_if_exists(path: &Path) -> io::Result<Option<File>> {
    match File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether nobody runs a command or is about to.
pub fn is_empty(store: &Store) -> Result<bool> {
    let _queue = Lock::exclusive(&store.lock_path("queue"))?;
    Ok(others(store, None)?.is_empty())
}

/// How many runs are going on or waiting.
pub fn length(store: &Store) -> Result<u32> {
    let _queue = Lock::exclusive(&store.lock_path("queue"))?;
    let tickets = others(store, None)?;
    let count = tickets.iter().filter(|ticket| ticket.state != ENDED);
    Ok(u32::try_from(count.count())?)
}

/// The other tickets. Call this with the queue locked.
fn others(store: &Store, own: Option<&PathBuf>) -> Result<Vec<Other>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(store.root.join("queue"))? {
        let path = entry?.path();
        if Some(&path) == own {
            continue;
        }
        let Some((number, job)) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.split_once('-'))
            .and_then(|(number, job)| Some((number.parse().ok()?, job.to_owned())))
        else {
            continue;
        };
        // A run that ends deletes its ticket at any time. Don't make a new one.
        let Some(file) = open_if_exists(&path)? else {
            continue;
        };
        if file.try_lock().is_ok() {
            // Its process was killed before it could clean up.
            job::clear(&job);
            let _ = fs::remove_file(&path);
            continue;
        }
        let text = fs::read_to_string(&path).unwrap_or_default();
        let mut words = text.split_whitespace();
        found.push(Other {
            number,
            state: words.next().unwrap_or_default().to_owned(),
            reserved: words.next().and_then(|n| n.parse().ok()).unwrap_or(0),
        });
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(max_jobs: usize, min_free_memory: u64) -> Config {
        Config {
            max_jobs,
            max_size: 0,
            max_run_size: 0,
            min_free: 0,
            max_idle: Default::default(),
            min_free_memory,
            nice: 0,
            path: vec![],
            shared: vec![],
        }
    }

    #[track_caller]
    fn waits(ticket: &Ticket, config: &Config) -> String {
        match ticket.try_start(config, 0).unwrap() {
            Turn::Wait(reason) => reason,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn space_is_reserved_until_it_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let two = config(2, 0);
        let [a, b] = [(); 2].map(|()| Ticket::take(&store).unwrap());
        // Two of these don't fit, whatever else happens to the disk meanwhile.
        let most = Space::of(dir.path()).unwrap().free / 4 * 3;
        assert_eq!(a.try_start(&two, most).unwrap(), Turn::Start);
        let Turn::NeedsSpace {
            wanted,
            others_running,
        } = b.try_start(&two, most).unwrap()
        else {
            panic!("both were let in")
        };
        assert_eq!((wanted, others_running), (2 * most, true));
        a.still_reserved(0).unwrap();
        assert_eq!(b.try_start(&two, most).unwrap(), Turn::Start);
    }

    #[test]
    fn some_go_first() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let one = config(1, 0);
        let [a, b] = [(); 2].map(|()| Ticket::take(&store).unwrap());
        assert_eq!(a.try_start(&one, 0).unwrap(), Turn::Start);
        let [first, second] = [(); 2].map(|()| Ticket::take_first(&store).unwrap());
        // It doesn't end what is running.
        assert!(first.try_hold(&one).unwrap().is_some());
        drop(a);
        assert!(waits(&b, &one).contains("2 ahead"));
        assert!(second.try_hold(&one).unwrap().unwrap().contains("1 ahead"));
        assert_eq!(first.try_hold(&one).unwrap(), None);
        drop(first);
        assert!(waits(&b, &one).contains("1 ahead"));
        assert_eq!(second.try_hold(&one).unwrap(), None);
        drop(second);
        assert_eq!(b.try_start(&one, 0).unwrap(), Turn::Start);
    }

    #[test]
    fn nobody_overtakes_a_run_that_waits_for_space() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let four = config(4, 0);
        let [a, b, c] = [(); 3].map(|()| Ticket::take(&store).unwrap());
        let most = Space::of(dir.path()).unwrap().free / 4 * 3;
        assert_eq!(a.try_start(&four, most).unwrap(), Turn::Start);
        let turn = b.try_start(&four, most).unwrap();
        assert!(matches!(turn, Turn::NeedsSpace { .. }), "{turn:?}");
        // It would fit, and so would the next one, forever.
        assert!(waits(&c, &four).contains("1 ahead"));
        drop(a);
        assert_eq!(b.try_start(&four, most).unwrap(), Turn::Start);
        assert_eq!(c.try_start(&four, 0).unwrap(), Turn::Start);
    }

    #[test]
    fn runs_start_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let one = config(1, 0);
        let [a, b, c] = [(); 3].map(|()| Ticket::take(&store).unwrap());
        assert!(waits(&b, &one).contains("1 ahead"));
        assert_eq!(a.try_start(&one, 0).unwrap(), Turn::Start);
        assert!(waits(&b, &one).contains("1 running)"));
        assert!(waits(&c, &one).contains("1 ahead"));
        a.ended().unwrap();
        waits(&c, &one);
        assert_eq!(b.try_start(&one, 0).unwrap(), Turn::Start);
        drop(b);
        assert_eq!(c.try_start(&one, 0).unwrap(), Turn::Start);
    }

    #[test]
    fn several_slots() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let two = config(2, 0);
        let [a, b, c] = [(); 3].map(|()| Ticket::take(&store).unwrap());
        assert_eq!(a.try_start(&two, 0).unwrap(), Turn::Start);
        waits(&c, &two);
        assert_eq!(b.try_start(&two, 0).unwrap(), Turn::Start);
        waits(&c, &two);
    }

    #[test]
    fn memory_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let ticket = Ticket::take(&store).unwrap();
        let reason = waits(&ticket, &config(1, u64::MAX));
        assert!(reason.contains("memory"), "{reason}");
    }

    #[test]
    fn the_ticket_of_a_dead_process_does_not_block() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        fs::write(store.root.join("queue/00000000000000000000-dead"), RUNNING).unwrap();
        let ticket = Ticket::take(&store).unwrap();
        assert_eq!(ticket.try_start(&config(1, 0), 0).unwrap(), Turn::Start);
        assert_eq!(fs::read_dir(store.root.join("queue")).unwrap().count(), 1);
    }
}
