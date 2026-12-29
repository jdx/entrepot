//! Keeping entrepot's directory within its limits. Runs do this when they are
//! done, so that nobody waits for it.

use crate::config::Config;
use crate::disk;
use crate::store::{Lock, Store, by_usefulness, modified};
use entrepot_snapshot::Objects;
use eyre::Result;
use std::fs;
use std::path::Path;
use std::time::Duration;

const DAY: Duration = Duration::from_secs(24 * 3600);

pub fn run(store: &Store, config: &Config) -> Result<()> {
    // One at a time is enough.
    let Some(_lock) = Lock::try_exclusive(&store.lock_path("housekeeping"))? else {
        return Ok(());
    };
    store.empty_trash();

    for copy in store.copies() {
        if copy.idle() > config.max_idle {
            // Whatever fails here must not keep the rest from being tidied.
            let _ = copy.delete_if_idle();
        }
    }
    for project in store.projects() {
        let Some(_unused) = Lock::try_exclusive(&project.lock_path())? else {
            continue;
        };
        if project.copies().is_empty() && old(&project.dir, config.max_idle) {
            let _ = store.discard(&project.dir);
            continue;
        }
        // The copies have their content by now. A file that another worktree
        // needs later is sent again.
        for blob in fs::read_dir(project.blobs())
            .into_iter()
            .flatten()
            .flatten()
        {
            if old(&blob.path(), DAY) {
                let _ = fs::remove_file(blob.path());
            }
        }
        if project.git().join("HEAD").exists() {
            let _ = Objects::tidy(&project.git());
        }
    }
    for binary in fs::read_dir(store.root.join("bin"))?.flatten() {
        // Every run marks the one it uses.
        if old(&binary.path(), 3 * DAY) {
            let _ = fs::remove_file(binary.path());
        }
    }

    let copies = by_usefulness(store.copies());
    let sizes: Vec<_> = copies.iter().map(|copy| copy.size()).collect();
    let shared: Vec<_> = store
        .projects()
        .into_iter()
        .map(|p| (disk::usage(&p.git()) + disk::usage(&p.blobs()), p))
        .collect();
    let mut total = sizes.iter().sum::<u64>() + shared.iter().map(|(size, _)| size).sum::<u64>();
    for (copy, size) in copies.iter().zip(sizes) {
        if total <= config.max_size {
            break;
        }
        if copy.delete_if_idle().unwrap_or(false) {
            total -= size;
        }
    }
    for (size, project) in shared {
        if total <= config.max_size {
            break;
        }
        if project.delete_if_unused().unwrap_or(false) {
            total -= size;
        }
    }
    store.empty_trash();
    store.make_room(config.min_free)?;
    Ok(())
}

fn old(path: &Path, limit: Duration) -> bool {
    modified(path).is_some_and(|t| t.elapsed().unwrap_or_default() > limit)
}
