//! Many runs, some of them killed, must not leave anything that isn't meant to
//! stay.

use crate::world::{World, eventually, servers, signal, signal_group};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

const RUNS: u32 = 100;
const WORKTREES: u32 = 4;
const MAX_SIZE: u64 = 12 << 20;

/// Numbers that look random and are the same every time.
fn scramble(n: u32) -> u64 {
    let x = (u64::from(n) + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^ (x >> 27)
}

fn size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    let inside = meta.is_dir().then(|| fs::read_dir(path).unwrap());
    let inside = inside.into_iter().flatten().flatten();
    meta.len() + inside.map(|entry| size(&entry.path())).sum::<u64>()
}

fn names(path: &Path) -> BTreeSet<String> {
    let entries = fs::read_dir(path).unwrap().flatten();
    entries
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect()
}

/// One run in a worktree, which it changes beforehand. Some are ended early in
/// one way or another.
fn one(world: &World, n: u32, killed: &AtomicU32) {
    let dir = world.dir.path().join(format!("tree{}", n % WORKTREES));
    let noise: Vec<u8> = (0..30_000)
        .flat_map(|i| scramble(n * 30_000 + i).to_le_bytes())
        .collect();
    fs::write(dir.join("noise"), noise).unwrap();
    // Every kind of thing that a build leaves: output, temporary files, and a
    // process in the background.
    let script = "echo $TMPDIR >>$HOME/tmpdirs; cp noise out.ignored; cp noise $TMPDIR/; \
                  setsid sleep 0.2 & sleep 0.05";
    let mut child = world
        .command_in(&dir, script)
        .spawn()
        .expect("entrepot starts");
    let after = Duration::from_millis(scramble(n) % 250);
    match n % 5 {
        0 => {
            std::thread::sleep(after);
            signal(child.id(), libc::SIGKILL);
        }
        1 => {
            std::thread::sleep(after);
            signal_group(child.id(), libc::SIGINT);
        }
        2 => {
            std::thread::sleep(after);
            // Whichever it is, also one that is tidying up after its client has
            // ended. On a slow machine there may not be one yet.
            loop {
                let ended = child.try_wait().unwrap().is_some();
                let pid = servers(world).into_iter().next();
                // SAFETY: no memory is involved. It may have ended by itself.
                if pid.is_some_and(|pid| unsafe { libc::kill(pid, libc::SIGKILL) } == 0) {
                    killed.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                if ended {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        _ => {}
    }
    child.wait().unwrap();
}

#[test]
fn many_runs_leave_only_what_is_meant_to_stay() {
    let world = World::new();
    world.worker_config(&format!(
        "min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_jobs = 4\nmax_size = '{MAX_SIZE}'\nmax_run_size = '1GiB'\n"
    ));
    for n in 0..WORKTREES {
        let tree = format!("../tree{n}");
        world.git(&["worktree", "add", "-q", "--detach", &tree]);
    }
    let killed = AtomicU32::new(0);
    std::thread::scope(|scope| {
        for tree in 0..WORKTREES {
            let (world, killed) = (&world, &killed);
            scope.spawn(move || {
                for i in 0..RUNS / WORKTREES {
                    one(world, i * WORKTREES + tree, killed);
                }
            });
        }
    });
    // Else this would test less than it says.
    assert!(killed.into_inner() >= 10);

    // The next run cleans up after the ones that were killed.
    eventually("they end", || servers(&world).is_empty());
    let root = world.root();
    let projects = root.join("projects");
    let project = projects.join(names(&projects).pop_first().expect("the project"));
    // Killed at the worst moment.
    fs::write(project.join("growth.1.tmp"), "1").unwrap();
    fs::create_dir_all(project.join("git.1-0.tmp/objects")).unwrap();
    fs::write(project.join("git/complete.1.tmp"), "").unwrap();
    assert_eq!(world.sh("true").code, 0);
    eventually("it settles", || servers(&world).is_empty());

    let known = [
        "bin", "disk", "locks", "notes", "projects", "queue", "trash",
    ];
    let known: BTreeSet<_> = known.map(str::to_owned).into();
    let unknown: Vec<_> = names(&root).difference(&known).cloned().collect();
    assert_eq!(unknown, [] as [&str; 0]);
    for empty in ["queue", "trash", "notes"] {
        assert_eq!(names(&root.join(empty)), BTreeSet::new(), "{empty}");
    }
    assert_eq!(names(&root.join("bin")).len(), 1);
    // One copy for each worktree, and the one that made the last run.
    let inside = names(&project);
    assert!(!inside.iter().any(|n| n.ends_with(".tmp")), "{inside:?}");
    let inside = names(&project.join("git"));
    assert!(!inside.iter().any(|n| n.ends_with(".tmp")), "{inside:?}");
    let copies = names(&project)
        .iter()
        .filter(|name| name.parse::<u32>().is_ok())
        .count();
    // What was sent goes first when space runs out, so no copy had to go.
    let expected = WORKTREES as usize..=WORKTREES as usize + 1;
    assert!(expected.contains(&copies), "{copies} copies");
    let kept = size(&root.join("projects"));
    assert!(kept <= MAX_SIZE + (4 << 20), "{kept} bytes");
    let pack = project.join("git/objects/pack");
    let partial = |name: &String| name.starts_with("tmp_");
    assert!(!pack.exists() || !names(&pack).iter().any(partial));

    // Nothing outside either.
    let home = world.dir.path().join("worker");
    let temporary = fs::read_to_string(home.join("tmpdirs")).unwrap();
    assert!(temporary.lines().count() > RUNS as usize / 3);
    for dir in temporary.lines() {
        assert!(!Path::new(dir).exists(), "{dir}");
        // What only macOS has.
        let record = Path::new(dir).with_extension("processes");
        assert!(!record.exists(), "{}", record.display());
    }
    let expected = [".cache", ".config", "tmpdirs"].map(str::to_owned);
    assert_eq!(names(&home), expected.into());
    assert_eq!(names(&home.join(".cache")).len(), 1);
}
