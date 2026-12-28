//! Who runs next. Each run has a ticket: a file that its process keeps locked,
//! so the ticket of a process that died is recognised and cleaned up.

use crate::config::{self, Config};
use crate::job;
use crate::store::{Lock, Store};
use entrepot_core::size::Size;
use eyre::Result;
use std::fs::{self, File};
use std::path::PathBuf;

#[derive(Debug)]
pub struct Ticket {
    store: Store,
    pub job: String,
    number: u64,
    path: PathBuf,
    /// Keeps the ticket's lock.
    _lock: Lock,
}

const WAITING: &str = "waiting";
const RUNNING: &str = "running";
const ENDED: &str = "ended";

impl Ticket {
    pub fn take(store: &Store) -> Result<Self> {
        let _queue = Lock::exclusive(&store.lock_path("queue"))?;
        // Clears the tickets of dead processes as well.
        let number = others(store, None)?
            .iter()
            .map(|other| other.number + 1)
            .max()
            .unwrap_or(0);
        let mut random = [0; 5];
        std::io::Read::read_exact(&mut File::open("/dev/urandom")?, &mut random)?;
        let job: String = random.iter().map(|b| format!("{b:02x}")).collect();
        let path = store.root.join("queue").join(format!("{number:020}-{job}"));
        let lock = Lock::exclusive(&path)?;
        fs::write(&path, WAITING)?;
        Ok(Self {
            store: store.clone(),
            job,
            number,
            path,
            _lock: lock,
        })
    }

    /// Start if it's this run's turn; otherwise say what it is waiting for.
    pub fn try_start(&self, config: &Config) -> Result<Option<String>> {
        let _queue = Lock::exclusive(&self.store.lock_path("queue"))?;
        let others = others(&self.store, Some(&self.path))?;
        let running = others.iter().filter(|t| t.state == RUNNING).count();
        let ahead = others
            .iter()
            .filter(|t| t.state == WAITING && t.number < self.number)
            .count();
        if running + ahead >= config.max_jobs {
            return Ok(Some(match ahead {
                0 => format!("waiting for a free slot ({running} running)"),
                _ => format!("waiting for a free slot ({running} running, {ahead} ahead)"),
            }));
        }
        if let Some(free) = config::memory("MemAvailable")
            && free < config.min_free_memory
        {
            return Ok(Some(format!(
                "waiting for memory ({} available, {} needed)",
                Size(free),
                Size(config.min_free_memory)
            )));
        }
        fs::write(&self.path, RUNNING)?;
        Ok(None)
    }

    /// Give up the slot. The ticket stays until all of the run's processes are gone.
    pub fn ended(&self) -> Result<()> {
        Ok(fs::write(&self.path, ENDED)?)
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
        if !path.exists() {
            continue;
        }
        if Lock::try_exclusive(&path)?.is_some() {
            // Its process was killed before it could clean up.
            job::clear(&job);
            let _ = fs::remove_file(&path);
            continue;
        }
        found.push(Other {
            number,
            state: fs::read_to_string(&path).unwrap_or_default(),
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
            min_free: 0,
            max_idle: Default::default(),
            min_free_memory,
            nice: 0,
            path: vec![],
        }
    }

    #[test]
    fn runs_start_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let one = config(1, 0);
        let [a, b, c] = [(); 3].map(|()| Ticket::take(&store).unwrap());
        assert!(b.try_start(&one).unwrap().is_some());
        assert_eq!(a.try_start(&one).unwrap(), None);
        assert!(b.try_start(&one).unwrap().unwrap().contains("1 running)"));
        assert!(c.try_start(&one).unwrap().unwrap().contains("1 ahead"));
        a.ended().unwrap();
        assert!(c.try_start(&one).unwrap().is_some());
        assert_eq!(b.try_start(&one).unwrap(), None);
        drop(b);
        assert_eq!(c.try_start(&one).unwrap(), None);
    }

    #[test]
    fn several_slots() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let two = config(2, 0);
        let [a, b, c] = [(); 3].map(|()| Ticket::take(&store).unwrap());
        assert_eq!(a.try_start(&two).unwrap(), None);
        assert!(c.try_start(&two).unwrap().is_some());
        assert_eq!(b.try_start(&two).unwrap(), None);
        assert!(c.try_start(&two).unwrap().is_some());
    }

    #[test]
    fn memory_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let ticket = Ticket::take(&store).unwrap();
        let reason = ticket.try_start(&config(1, u64::MAX)).unwrap().unwrap();
        assert!(reason.contains("memory"), "{reason}");
    }

    #[test]
    fn the_ticket_of_a_dead_process_does_not_block() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        fs::write(store.root.join("queue/00000000000000000000-dead"), RUNNING).unwrap();
        let ticket = Ticket::take(&store).unwrap();
        assert_eq!(ticket.try_start(&config(1, 0)).unwrap(), None);
        assert_eq!(fs::read_dir(store.root.join("queue")).unwrap().count(), 1);
    }
}
