//! Which of several machines gets a run.

use crate::config::{System, Worker};
use crate::run::{Unsuitable, cache_dir, queue_length, run_or, say};
use crate::ssh::{OnStall, Unreachable};
use crate::{RunOptions, identity};
use entrepot_core::{Hash, write_atomic};
use entrepot_snapshot::git::Repo;
use jdx_err::{Context as _, Result};
use std::path::PathBuf;

/// Run a command on one of `workers`, which all run `system`.
///
/// A worktree stays on the machine that it used before, because its build output
/// is there. A new one goes where the fewest runs are. When a machine can't be
/// reached or lacks something, another one takes over.
pub fn run_on_any(workers: Vec<Worker>, system: System, options: &RunOptions) -> Result<i32> {
    let repo = Repo::find(&std::env::current_dir().wrap_err("could not find this directory")?)?;
    let worktree = identity::worktree(&repo.git_dir);
    let memory = Memory::new(&worktree, system);
    let mut left = workers;
    loop {
        let worker = pick(&mut left, &worktree, &memory);
        if options.verbose {
            say(&format!("entrepot: using worker `{}`", worker.name));
        }
        let on_stall = if left.is_empty() {
            OnStall::Exit
        } else {
            OnStall::Fail
        };
        match run_or(&worker, options, on_stall) {
            // Not started, so another one can do it.
            Err(e) if (e.is::<Unreachable>() || e.is::<Unsuitable>()) && !left.is_empty() => {
                say(&format!("entrepot: {e}\nentrepot: trying another worker"));
            }
            result => return result,
        }
    }
}

/// Take one out of `workers`, of which there is at least one.
fn pick(workers: &mut Vec<Worker>, worktree: &str, memory: &Memory) -> Worker {
    let known = memory.recall();
    let known = workers.iter().position(|w| Some(&w.name) == known.as_ref());
    let chosen = known.unwrap_or_else(|| match workers.len() {
        1 => 0,
        _ => shortest(&lengths(workers), worktree),
    });
    let worker = workers.remove(chosen);
    memory.keep(&worker.name);
    worker
}

/// How many runs each of them has, None where it can't be found out.
fn lengths(workers: &[Worker]) -> Vec<Option<u32>> {
    std::thread::scope(|scope| {
        let asked: Vec<_> = workers
            .iter()
            .map(|worker| scope.spawn(|| queue_length(worker).ok()))
            .collect();
        let answers = asked.into_iter();
        answers.map(|a| a.join().unwrap_or_default()).collect()
    })
}

/// The one with the fewest runs. Between equals, the worktree decides, so that
/// not all go to the same one.
fn shortest(lengths: &[Option<u32>], worktree: &str) -> usize {
    let start = usize::from(Hash::of(worktree.as_bytes()).0[0]);
    (0..lengths.len())
        .map(|i| (start + i) % lengths.len())
        .min_by_key(|i| lengths[*i].unwrap_or(u32::MAX))
        .expect("there is at least one")
}

/// A file that says which worker a worktree used last. Losing it costs a build
/// from the start, so errors are ignored.
struct Memory(Option<PathBuf>);

impl Memory {
    fn new(worktree: &str, system: System) -> Self {
        Self(cache_dir().map(|dir| dir.join(format!("{worktree}.{}", system.name()))))
    }

    fn recall(&self) -> Option<String> {
        std::fs::read_to_string(self.0.as_ref()?).ok()
    }

    /// Written each time, because files that nobody writes for a month go.
    fn keep(&self, worker: &str) {
        if let Some(file) = &self.0 {
            if let Some(dir) = file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = write_atomic(file, worker.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shortest_queue_wins_and_equals_share() {
        for worktree in ["a", "b", "c"] {
            assert_eq!(shortest(&[Some(2), Some(1), None], worktree), 1);
            assert_eq!(shortest(&[None, Some(9)], worktree), 1);
        }
        let of = |i: u32| shortest(&[Some(0), Some(0)], &i.to_string());
        let first = (0..100).filter(|i| of(*i) == 0).count();
        assert!((25..75).contains(&first), "{first}");
    }
}
