//! Limits on the worker's disk.

use crate::world::{World, eventually, finish, read_until, servers};
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

#[test]
fn nothing_starts_when_too_little_is_free() {
    let world = World::new();
    world.sh("true");
    assert_eq!(world.copies(), 1);
    // More than any disk has.
    world.worker_config("min_free = '100000TiB'");
    let result = world.sh("echo ran");
    assert_eq!((result.code, &*result.stdout), (125, ""));
    assert!(
        result.stderr.contains("the worker's disk is nearly full"),
        "{}",
        result.stderr
    );
    // It tried to make room first.
    assert_eq!(world.copies(), 0);
}

#[test]
fn copies_beyond_the_limit_are_deleted_oldest_first() {
    let world = World::new();
    let config = "min_free = '1MiB'\nmin_free_memory = '1MiB'\n";
    world.worker_config(&format!("{config}max_size = '25MiB'\n"));
    let run = |name: &str| {
        let dir = format!("../{name}");
        world.git(&["worktree", "add", "-q", "-b", name, &dir]);
        let script = "head -c 10000000 /dev/urandom >big.ignored";
        let mut command = world.entrepot(&["run", "--", "sh", "-c", script]);
        command.current_dir(world.dir.path().join(name));
        assert!(command.output().unwrap().status.success());
    };
    run("first");
    let first = world.in_copies(".");
    run("second");
    eventually("it settles", || !busy(&world));
    let second = world.in_copies(".");
    assert_eq!((first.len(), second.len()), (1, 2));
    run("third");
    eventually("the oldest is deleted", || {
        !busy(&world) && world.copies() == 2
    });
    let gone: Vec<_> = second.iter().filter(|path| !path.exists()).collect();
    assert_eq!(gone, [&first[0]]);
}

#[test]
fn what_a_project_leaves_behind_counts_too() {
    let world = World::new();
    // Its history alone is beyond the limit.
    let noise: Vec<u8> = (0..400_000_u32)
        .flat_map(|n| scramble(n).to_le_bytes())
        .collect();
    std::fs::write(world.repo().join("noise"), noise).unwrap();
    world.git(&["add", "-A"]);
    world.git(&["commit", "-qm", "noise"]);
    world.worker_config("min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_size = '1MiB'\n");
    assert_eq!(world.sh("true").code, 0);
    let projects = world.root().join("projects");
    eventually("nothing is left", || {
        !busy(&world) && std::fs::read_dir(&projects).unwrap().count() == 0
    });
    // And it can start again from nothing.
    assert_eq!(world.sh("git log -1 --format=%s").stdout, "noise\n");
}

/// Bytes that don't compress.
fn scramble(n: u32) -> u64 {
    let x = (u64::from(n) + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^ (x >> 27)
}

#[test]
fn a_run_that_adds_too_much_is_stopped() {
    let world = World::new();
    let config = "min_free = '1MiB'\nmin_free_memory = '1MiB'\n";
    world.worker_config(&format!("{config}max_run_size = '20MiB'\n"));
    let fill = |file: &str, mib: u32, seconds: u32| {
        let bytes = mib << 20;
        let script = format!("head -c {bytes} /dev/zero >{file}; sleep {seconds}; echo done");
        world.sh(&script)
    };
    assert_eq!(fill("a.ignored", 15, 1).stdout, "done\n");
    eventually("it settles", || !busy(&world));
    // Only what a run adds counts, not what was there.
    assert_eq!(fill("b.ignored", 15, 3).stdout, "done\n");
    eventually("it settles", || !busy(&world));
    for file in ["c.ignored", "$TMPDIR/c"] {
        eventually("it settles", || !busy(&world));
        let result = fill(file, 25, 60);
        assert_eq!((result.code, &*result.stdout), (125, ""));
        assert!(
            result.stderr.contains("one run may add 20.0 MiB"),
            "{}",
            result.stderr
        );
    }
}

#[test]
fn only_what_a_run_adds_counts_and_all_of_it() {
    let world = World::new();
    world.worker_config("min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_run_size = '20MiB'");
    for file in ["a", "b"] {
        world.sh(&format!("head -c 15728640 /dev/zero >{file}.ignored"));
        eventually("it settles", || !busy(&world));
    }
    // Links take no space, also those in the other directory.
    let result = world.sh("ln *.ignored $TMPDIR/; sleep 2; echo done");
    assert_eq!(result.stdout, "done\n", "{}", result.stderr);
    eventually("it settles", || !busy(&world));
    // This one writes at once.
    let result = world.sh("head -c 26214400 /dev/zero >c.ignored; sleep 60; echo done");
    assert_eq!((result.code, &*result.stdout), (125, ""));
    assert!(
        result.stderr.contains("one run may add 20.0 MiB"),
        "{}",
        result.stderr
    );
}

#[test]
fn what_a_run_only_opens_does_not_count_as_added() {
    let world = World::new();
    world.worker_config("min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_run_size = '20MiB'");
    for script in [
        "mkdir a.ignored; head -c 15728640 /dev/zero >a.ignored/1",
        "head -c 15728640 /dev/zero >a.ignored/2; chmod 0 a.ignored",
    ] {
        let result = world.sh(script);
        assert_eq!(result.code, 0, "{}", result.stderr);
        eventually("it settles", || !busy(&world));
    }
    let result = world
        .sh("ls -ld a.ignored | cut -c1-10; chmod 700 a.ignored; ls a.ignored; sleep 2; echo done");
    assert_eq!(
        result.stdout, "d---------\n1\n2\ndone\n",
        "{}",
        result.stderr
    );
}

#[test]
fn closed_directories_hide_nothing_that_a_run_adds() {
    let world = World::new();
    world.worker_config("min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_run_size = '20MiB'");
    for script in [
        "mkdir a.ignored; head -c 15728640 /dev/zero >a.ignored/1",
        "head -c 15728640 /dev/zero >a.ignored/2; chmod 0 a.ignored",
    ] {
        assert_eq!(world.sh(script).code, 0);
        eventually("it settles", || !busy(&world));
    }
    let result = world.sh("head -c 26214400 /dev/zero >b.ignored; sleep 20; echo done");
    assert_eq!((result.code, &*result.stdout), (125, ""));
}

#[test]
fn what_a_snapshot_deletes_makes_no_room_for_a_run() {
    let world = World::new();
    world.worker_config("min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_run_size = '20MiB'");
    for file in ["a", "b"] {
        let script = format!("head -c 15728640 /dev/zero >{file}.ignored");
        assert_eq!(world.sh(&script).code, 0);
        eventually("it settles", || !busy(&world));
    }
    // Now they aren't ignored any more, and so they go.
    world.write("repo/.gitignore", "");
    let result = world.sh("ls *.ignored; head -c 26214400 /dev/zero >c; sleep 20; echo done");
    assert_eq!((result.code, &*result.stdout), (125, ""));
}

#[test]
fn closing_and_linking_does_not_change_what_a_run_may_add() {
    let add = "head -c 26214400 /dev/zero >b.ignored; sleep 20; echo done";
    let cases = [
        // How a run begins that finds 15 MiB in each of two directories, what it
        // does then, and whether that is stopped.
        ("chmod 0 d.ignored e.ignored", add, true),
        (
            "ln d.ignored/a d.ignored/b; chmod 0 d.ignored e.ignored",
            add,
            true,
        ),
        (
            "chmod 700 *.ignored; ln d.ignored/a $TMPDIR/d; ln e.ignored/a $TMPDIR/e; \
             chmod 0 *.ignored",
            "sleep 2; echo done",
            false,
        ),
        (
            "chmod 700 *.ignored; mv d.ignored/a f.ignored; mv e.ignored/a g.ignored; \
             chmod 0 [de].ignored",
            "sleep 2; echo done",
            false,
        ),
        // It is closed only after it was measured during the run.
        (
            "mkdir f.ignored; head -c 15728640 /dev/zero >f.ignored/a; sleep 2; chmod 0 f.ignored",
            "head -c 15728640 /dev/zero >b.ignored; sleep 20; echo done",
            true,
        ),
    ];
    std::thread::scope(|scope| {
        for (begin, next, stopped) in cases {
            scope.spawn(move || {
                let world = World::new();
                world.worker_config(
                    "min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_run_size = '20MiB'",
                );
                for dir in ["d.ignored", "e.ignored"] {
                    let script = format!("mkdir {dir}; head -c 15728640 /dev/zero >{dir}/a");
                    assert_eq!(world.sh(&script).code, 0);
                    eventually("it settles", || !busy(&world));
                }
                if begin.starts_with("chmod 700") {
                    assert_eq!(world.sh("chmod 0 *.ignored").code, 0);
                    eventually("it settles", || !busy(&world));
                }
                let result = world.sh(&format!("{begin}; {next}"));
                let expected = if stopped { (125, "") } else { (0, "done\n") };
                assert_eq!((result.code, &*result.stdout), expected, "{begin}");
            });
        }
    });
}

#[test]
fn what_an_update_replaces_does_not_change_what_a_run_may_add() {
    let add = "head -c 26214400 /dev/zero >b.ignored; sleep 20; echo done";
    let cases = [
        // What a command leaves, what the next one does, and whether that is
        // stopped. Each of the first ones goes when the copy is updated.
        (
            "git init -q d; head -c 15728640 /dev/zero >d/a; ln d/a d/b",
            add,
            true,
        ),
        (
            "mkdir -p .git/logs; head -c 15728640 /dev/zero >.git/logs/a",
            add,
            true,
        ),
        (
            "cd ../..; rm -r work; head -c 15728640 /dev/zero >work",
            add,
            true,
        ),
        (
            "d=$PWD; cd ..; rm -r $d; head -c 15728640 /dev/zero >$d",
            add,
            true,
        ),
        // This was never in the copy.
        (
            "mkdir -p ~/other/objects; rm -r .git; ln -s ~/other .git; \
             head -c 15728640 /dev/zero | tee ~/other/objects/a >~/other/objects/b; \
             head -c 15728640 /dev/zero >d.ignored",
            "sleep 2; echo done",
            false,
        ),
    ];
    std::thread::scope(|scope| {
        for (leave, next, stopped) in cases {
            scope.spawn(move || {
                let world = World::new();
                world.worker_config(
                    "min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_run_size = '20MiB'",
                );
                // Together they are more than one run may add.
                for script in ["head -c 15728640 /dev/zero >c.ignored", leave] {
                    assert_eq!(world.sh(script).code, 0, "{leave}");
                    eventually("it settles", || !busy(&world));
                }
                let result = world.sh(next);
                let expected = if stopped { (125, "") } else { (0, "done\n") };
                assert_eq!((result.code, &*result.stdout), expected, "{leave}");
            });
        }
    });
}

#[test]
fn what_is_deleted_from_an_inherited_copy_makes_no_room_for_a_run() {
    let world = World::new();
    world.worker_config("min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_run_size = '20MiB'");
    let run = |tree: &str, script: &str| {
        let dir = world.dir.path().join(tree);
        let mut command = world.command_in(&dir, script);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let result = crate::world::Result::from(command.output().unwrap());
        eventually("it settles", || !busy(&world));
        result
    };
    world.git(&["worktree", "add", "-q", "--detach", "../first"]);
    for file in ["a", "b"] {
        let result = run(
            "first",
            &format!("head -c 15728640 /dev/zero >{file}.ignored"),
        );
        assert_eq!(result.code, 0, "{}", result.stderr);
    }
    world.git(&["worktree", "remove", "--force", "../first"]);
    world.git(&["worktree", "add", "-q", "--detach", "../second"]);
    let result = run(
        "second",
        "ls *.ignored; head -c 26214400 /dev/zero >c.ignored; sleep 60; echo done",
    );
    assert_eq!((result.code, &*result.stdout), (125, ""));
    assert!(
        result.stderr.contains("one run may add 20.0 MiB"),
        "{}",
        result.stderr
    );
    // It did take the other one over.
    assert_eq!(world.copies(), 1);
}

#[test]
fn a_wrong_guess_of_the_space_needed_does_not_stop_a_run() {
    let world = World::new();
    world.worker_config("min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_run_size = '100000TiB'");
    // A fifth of that is reserved for a first run, more than any disk has.
    let result = world.sh("echo fine");
    assert_eq!(
        (result.code, &*result.stdout),
        (0, "fine\n"),
        "{}",
        result.stderr
    );
}

#[test]
fn what_could_not_be_measured_before_a_run_does_not_count_as_added() {
    // Too deep for a path from the top. Directories of another user, which would
    // do as well, need root.
    let down = "top=$PWD; mkdir -p deep.ignored; cd deep.ignored; \
                for i in $(seq 24); do n=$(printf %0200d $i); mkdir -p $n; cd -P $n; done";
    let cases = [
        ("mv a $top/a.ignored; mv b $top/b.ignored; sleep 2", false),
        ("head -c 26214400 /dev/zero >$top/c.ignored; sleep 20", true),
        (
            "mv a $top/a.ignored; head -c 26214400 /dev/zero >$top/c.ignored; sleep 20",
            true,
        ),
    ];
    std::thread::scope(|scope| {
        for (script, stopped) in cases {
            scope.spawn(move || {
                let world = World::new();
                world.worker_config(
                    "min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_run_size = '20MiB'",
                );
                for file in ["a", "b"] {
                    let result = world.sh(&format!("{down}; head -c 15728640 /dev/zero >{file}"));
                    assert_eq!(result.code, 0, "{}", result.stderr);
                    eventually("it settles", || !busy(&world));
                }
                let result = world.sh(&format!("{down}; ls; {script}; echo done"));
                let expected = if stopped {
                    (125, "a\nb\n")
                } else {
                    (0, "a\nb\ndone\n")
                };
                assert_eq!(
                    (result.code, &*result.stdout),
                    expected,
                    "{script}: {}",
                    result.stderr
                );
            });
        }
    });
}

#[test]
fn directories_of_other_tools_are_watched() {
    let world = World::new();
    world.worker_config(
        "min_free = '1MiB'\nmin_free_memory = '1MiB'\n\
         [shared.good]\npath = '~/good'\nmax_size = '1MiB'\nclean = ['sh', '-c', 'rm ~/good/old']\n\
         [shared.bad]\npath = '~/bad'\nmax_size = '1MiB'\n",
    );
    let big = "x".repeat(2_000_000);
    for file in ["good/old", "good/new", "bad/old"] {
        world.write(
            &format!("worker/{file}"),
            if file.ends_with("new") { "x" } else { &big },
        );
    }
    // Caches are often moved to another disk like this.
    let home = world.dir.path().join("worker");
    fs::rename(home.join("bad"), home.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink("elsewhere", home.join("bad")).unwrap();
    let first = world.sh("true");
    assert!(!first.stderr.contains("allowed"), "{}", first.stderr);
    eventually("it settles", || !busy(&world));
    let exists = |file: &str| world.dir.path().join("worker").join(file).exists();
    // Its own tool deleted something. entrepot itself never does.
    assert!(!exists("good/old") && exists("good/new") && exists("bad/old"));
    let second = world.sh("true").stderr;
    assert!(
        second.contains("/bad` on the worker takes 1.9 MiB") && !second.contains("/good"),
        "{second}"
    );
    // Not every time.
    assert!(!world.sh("true").stderr.contains("allowed"));
    eventually("it settles", || !busy(&world));

    // A new limit counts at once.
    let notes = world.root().join("notes");
    let note = |name: &str| notes.join(name).exists();
    assert!(note("shared-bad.dir"));
    let config = |max: &str| {
        world.worker_config(&format!(
            "min_free = '1MiB'\nmin_free_memory = '1MiB'\n[shared.bad]\npath = '~/bad'\nmax_size = '{max}'\n"
        ));
        world.sh("true");
        eventually("it settles", || !busy(&world));
    };
    config("9MiB");
    assert!(!note("shared-bad.dir"));
    config("1MiB");
    assert!(note("shared-bad.dir"));
    // What isn't watched any more isn't talked about either, nor is what a
    // process that was killed was about to write.
    world.write("worker/.cache/entrepot/notes/disk.1.tmp", "half a");
    world.worker_config("min_free = '1MiB'\nmin_free_memory = '1MiB'\n");
    world.sh("true");
    eventually("it settles", || !busy(&world));
    assert_eq!(std::fs::read_dir(&notes).unwrap().count(), 0);
    assert!(!world.root().join("shared-bad.dir").exists());
}

/// Whether a run is still tidying up.
fn busy(world: &World) -> bool {
    let root = world.root().display().to_string();
    !crate::world::processes(|c| c.contains(&root)).is_empty()
}

#[test]
fn copies_that_are_not_used_are_deleted() {
    let world = World::new();
    world.sh("true");
    world.git(&["worktree", "add", "-q", "-b", "other", "../other"]);
    eventually("it settles", || !busy(&world));
    let used = world.in_copies("../../used").pop().unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(73 * 3600);
    let file = std::fs::File::options().write(true).open(&used).unwrap();
    file.set_modified(old).unwrap();
    // A run elsewhere, in another project so that it can't take the copy over.
    world.write("repo2/file", "x");
    for args in [&["init", "-q"][..], &["add", "-A"]] {
        let dir = world.dir.path().join("repo2");
        Command::new("git")
            .current_dir(dir)
            .args(args)
            .status()
            .unwrap();
    }
    let mut command = world.entrepot(&["run", "--", "true"]);
    command.current_dir(world.dir.path().join("repo2"));
    assert!(command.output().unwrap().status.success());
    eventually("it is deleted", || !used.exists());
}

/// A real filesystem that is too small: one that the environment names, else a
/// new one in a namespace, where the machine allows that. One test at a time
/// can have it.
fn small_disk(world: &mut World) -> bool {
    static ONE: Mutex<()> = Mutex::new(());
    world.alone = Some(ONE.lock().unwrap_or_else(|e| e.into_inner()));
    if let Some(disk) = std::env::var_os("ENTREPOT_TEST_SMALL_DISK") {
        world.elsewhere = Some(tempfile::tempdir_in(disk).unwrap());
        let config = format!(
            "worker = 'oak'\n[workers.oak]\nroot = '{}'\n",
            world.root().display()
        );
        world.write("home/.config/entrepot/config.toml", &config);
        return true;
    }
    let root = world.root();
    std::fs::create_dir_all(&root).unwrap();
    let size = 200 * 1024 * 1024;
    world.wrapper = format!(
        "bwrap --dev-bind / / --size {size} --tmpfs {}",
        root.display()
    );
    let works = Command::new("sh")
        .args(["-c", &format!("{} true", world.wrapper)])
        .status()
        .is_ok_and(|status| status.success());
    if !works {
        eprintln!("skipped: no small filesystem to test with");
    }
    works
}

#[test]
fn a_full_disk_is_no_failure_while_the_last_run_lets_go_of_it() {
    let mut world = World::new();
    // One in a namespace is another one for each run.
    if !small_disk(&mut world) || world.elsewhere.is_none() {
        eprintln!("skipped: this needs ENTREPOT_TEST_SMALL_DISK");
        return;
    }
    world.worker_config(
        "min_free = '20MiB'\nmin_free_memory = '1MiB'\nmax_run_size = '300MiB'\nmax_jobs = 1",
    );
    world.git(&["worktree", "add", "-q", "-b", "other", "../other"]);
    // It ends while something of it still uses its copy, which can't be deleted
    // until then.
    let first = world.start(&format!(
        "{}; free=$(df -Pk . | awk 'END {{ print $4 }}'); \
         head -c $((free - 12000))K /dev/zero >big.ignored; setsid sleep 1 & sleep 0.2",
        world.gate()
    ));
    eventually("it runs", || world.copies() == 1);
    let mut command = world.command_in(&world.dir.path().join("other"), "echo fine");
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut second = command.spawn().unwrap();
    let _err = read_until(&mut second, "waiting for a free slot");
    world.open_gate();
    let first = finish(first);
    assert_eq!(first.code, 0, "{}", first.stderr);
    let second = second.wait_with_output().unwrap();
    assert_eq!(
        (second.status.code(), &*second.stdout),
        (Some(0), &b"fine\n"[..])
    );
    eventually("it settles", || !busy(&world));
}

#[test]
fn what_running_commands_write_is_not_taken_for_something_unknown() {
    let world = World::new();
    world.git(&["worktree", "add", "-q", "-b", "other", "../other"]);
    world.worker_config("min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_jobs = 2");
    let first = world.start(&world.gate());
    eventually("it runs", || world.copies() == 1);
    let mut other = world.command_in(&world.dir.path().join("other"), "true");
    assert!(other.status().unwrap().success());
    eventually("the second has tidied up", || servers(&world).len() == 1);
    // Its files are still growing, so nobody can say what belongs to it.
    let sample = world.root().join("disk");
    assert!(!sample.exists());
    world.open_gate();
    assert_eq!(finish(first).code, 0);
    eventually("the first has tidied up", || servers(&world).is_empty());
    assert!(sample.exists());

    // The same goes for a run that only receives its files yet. This one can't
    // go on because somebody tidies its project.
    fs::remove_file(&sample).unwrap();
    let projects = fs::read_dir(world.root().join("projects")).unwrap();
    let project = projects.flatten().next().unwrap().file_name();
    let lock = fs::File::open(world.root().join("locks").join(project)).unwrap();
    lock.lock().unwrap();
    let mut first = world.start("true");
    let _err = read_until(&mut first, "are tidied");
    world.git(&["clone", "-q", ".", "../another"]);
    let mut other = world.command_in(&world.dir.path().join("another"), "true");
    assert!(other.status().unwrap().success());
    eventually("the second has tidied up", || servers(&world).len() == 1);
    assert!(!sample.exists());
    drop(lock);
    assert!(first.wait().unwrap().success());
    eventually("the first has tidied up", || servers(&world).is_empty());
    assert!(sample.exists());
}

#[test]
fn a_disk_that_fills_up_is_not_taken_for_a_failing_command() {
    let mut world = World::new();
    if !small_disk(&mut world) {
        return;
    }
    world.worker_config("min_free = '20MiB'\nmin_free_memory = '1MiB'\nmax_run_size = '190MiB'");
    // It fails by itself with "no space left on device".
    let result = world.sh("cat /dev/zero >big.ignored; exit 1");
    assert_eq!(result.code, 125, "{}", result.stderr);
    assert!(result.stderr.contains("filled up"), "{}", result.stderr);
    // It doesn't mind.
    let result = world.sh("cat /dev/zero >big.ignored; exit 0");
    assert_eq!(result.code, 125, "{}", result.stderr);
    assert!(result.stderr.contains("filled up"), "{}", result.stderr);
    // It would go on for a long time.
    let result = world.sh("cat /dev/zero >big.ignored; sleep 600");
    assert_eq!(result.code, 125, "{}", result.stderr);
    assert!(result.stderr.contains("filled up"), "{}", result.stderr);
    // Afterwards there is room again.
    let result = world.sh("echo fine");
    assert_eq!(
        (result.code, &*result.stdout),
        (0, "fine\n"),
        "{}",
        result.stderr
    );

    // Too much to send.
    let big = vec![7; 300 * 1024 * 1024];
    std::fs::write(world.repo().join("big"), big).unwrap();
    let result = world.sh("true");
    assert_eq!(result.code, 125, "{}", result.stderr);
    assert!(
        result.stderr.contains("the worker's disk is full"),
        "{}",
        result.stderr
    );
    eventually("it settles", || !busy(&world));
}

#[test]
fn a_project_may_have_the_name_of_any_file_of_entrepot() {
    let world = World::new();
    for name in [
        "owner",
        "used",
        "size",
        "wanted",
        "inherited",
        "tools",
        "state",
        "incoming",
        "scan.git",
        "work",
        "1",
    ] {
        world.git(&["clone", "-q", ".", &format!("../{name}")]);
        for n in 1..3 {
            let mut command = world.entrepot(&[
                "run",
                "--",
                "sh",
                "-c",
                "echo x >>n.ignored; grep -c x n.ignored; cat file",
            ]);
            command.current_dir(world.dir.path().join(name));
            let result = crate::world::Result::from(command.output().unwrap());
            assert_eq!(
                (result.code, result.stdout),
                (0, format!("{n}\none\n")),
                "{name}: {}",
                result.stderr
            );
        }
    }
}

#[test]
fn a_copy_that_a_command_made_read_only_can_be_replaced() {
    let world = World::new();
    world.sh("echo x >x.ignored; chmod 555 .");
    let result = world.run_with(&["--fresh"], &["ls"]);
    assert_eq!(result.stdout, "file\n", "{}", result.stderr);
    world.sh("chmod 555 . ..");
    let result = world.run_with(&["--fresh"], &["ls"]);
    assert_eq!(result.stdout, "file\n", "{}", result.stderr);
    world.sh("chmod 555 . ..");
    assert!(world.entrepot(&["clean"]).status().unwrap().success());
    assert_eq!(world.copies(), 0);
}

#[test]
fn a_copy_whose_own_directory_is_read_only_can_be_used() {
    let world = World::new();
    for flags in [&[][..], &["--fresh"]] {
        world.sh("chmod 555 . .. ../..");
        let result = world.run_with(flags, &["ls"]);
        assert_eq!(result.stdout, "file\n", "{flags:?}: {}", result.stderr);
    }
}

#[test]
fn a_copy_that_a_command_closed_is_opened_again() {
    let world = World::new();
    world.sh("touch kept.ignored; chmod 000 ../..");
    let result = world.sh("ls");
    // The same copy, with what was built there.
    assert_eq!(result.stdout, "file\nkept.ignored\n", "{}", result.stderr);
    assert_eq!(world.copies(), 1);
}

#[test]
fn nothing_is_written_through_a_link_in_place_of_a_copy() {
    let world = World::new();
    let outside = world.dir.path().join("outside");
    let names = ["owner", "used", "wanted", "inherited", "size", "tools"];
    for name in names {
        world.write(&format!("outside/{name}"), "theirs");
    }
    let unchanged = |when: &str| {
        let mut found: Vec<_> = std::fs::read_dir(&outside).unwrap().flatten().collect();
        found.retain(|file| std::fs::read(file.path()).is_ok_and(|text| text == b"theirs"));
        assert_eq!(found.len(), names.len(), "{when}");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), names.len());
    };
    // Replaced while it is in use.
    world.sh(&format!(
        "cd ../.. && mv \"$PWD\" '{}' && ln -s '{}' \"$PWD\"",
        world.dir.path().join("moved").display(),
        outside.display()
    ));
    eventually("it settles", || !busy(&world));
    unchanged("at the end of the run");
    let result = world.sh("ls");
    assert_eq!(result.stdout, "file\n", "{}", result.stderr);
    eventually("it settles", || !busy(&world));
    unchanged("in the next run");
    assert_eq!(world.copies(), 1);
}

#[test]
fn nothing_is_deleted_through_a_link_in_a_read_only_copy() {
    let world = World::new();
    for flags in [&[][..], &["--fresh"]] {
        world.write("outside/repo/precious", "x");
        let outside = world.dir.path().join("outside");
        for dir in [&outside, &outside.join("repo")] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        world.sh(&format!(
            "cd ../.. && mv work old && ln -s '{}' work && chmod 555 .",
            outside.display()
        ));
        let result = world.run_with(flags, &["ls"]);
        assert!(outside.join("repo/precious").exists(), "{flags:?}");
        for dir in [&outside, &outside.join("repo")] {
            let mode = std::fs::metadata(dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755, "{flags:?}");
        }
        assert_eq!(result.stdout, "file\n", "{flags:?}: {}", result.stderr);
        // For the next round.
        assert!(world.entrepot(&["clean"]).status().unwrap().success());
    }
}

#[test]
fn something_that_cannot_be_deleted_does_not_stop_the_tidying() {
    let world = World::new();
    world.sh("true");
    let root = world.root();
    let bad = root.join("projects/bad-1");
    std::fs::create_dir_all(bad.join("1/repo")).unwrap();
    let read_only = std::fs::Permissions::from_mode(0o555);
    std::fs::set_permissions(&bad, read_only).unwrap();
    let old = root.join("bin/entrepot-old");
    std::fs::write(&old, "").unwrap();
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(30 * 24 * 3600);
    let file = std::fs::File::options().write(true).open(&old).unwrap();
    file.set_modified(long_ago).unwrap();
    world.sh("true");
    eventually("the old build is deleted", || !old.exists());
    std::fs::set_permissions(&bad, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_tool_that_hangs_does_not_stop_the_tidying_for_good() {
    let world = World::new();
    let sleep = format!("60.98{}", std::process::id());
    // macOS doesn't tell the session.
    let session = if cfg!(target_os = "macos") {
        "pgid"
    } else {
        "sid"
    };
    world.worker_config(&format!(
        "min_free = '1MiB'\nmin_free_memory = '1MiB'\n\
         [shared.big]\npath = '~/big'\nmax_size = '1KiB'\nclean = ['sh', '-c', 'echo $$ $(ps -o {session}= -p $$) >~/session; sleep {sleep} & sleep {sleep}']\n",
    ));
    world.write("worker/big/file", &"x".repeat(100_000));
    world.sh("true");
    eventually("it starts", || !world.alive(&sleep).is_empty());
    eventually("it ends", || world.alive(&sleep).is_empty());
    // All of its session is ended, so it must have one of its own.
    let session = fs::read_to_string(world.dir.path().join("worker/session")).unwrap();
    let (own, session) = session.trim().split_once(' ').unwrap();
    assert_eq!(own, session);
    eventually("the tidying is done", || !busy(&world));
}

#[test]
fn what_a_tool_leaves_in_the_background_is_ended() {
    let world = World::new();
    let sleep = format!("60.96{}", std::process::id());
    world.worker_config(&format!(
        "min_free = '1MiB'\nmin_free_memory = '1MiB'\n\
         [shared.big]\npath = '~/big'\nmax_size = '1KiB'\n\
         clean = ['sh', '-c', 'sleep {sleep} & echo >~/cleaned']\n",
    ));
    world.write("worker/big/file", &"x".repeat(100_000));
    world.sh("true");
    let cleaned = world.dir.path().join("worker/cleaned");
    eventually("it was cleaned", || cleaned.exists() && !busy(&world));
    eventually("it ends", || world.alive(&sleep).is_empty());
}

#[test]
fn a_tool_that_hangs_is_ended_even_when_the_worker_was_killed() {
    let world = World::new();
    let sleep = format!("60.97{}", std::process::id());
    world.worker_config(&format!(
        "min_free = '1MiB'\nmin_free_memory = '1MiB'\n\
         [shared.big]\npath = '~/big'\nmax_size = '1KiB'\nclean = ['sleep', '{sleep}']\n",
    ));
    world.write("worker/big/file", &"x".repeat(100_000));
    world.sh("true");
    eventually("it starts", || !world.alive(&sleep).is_empty());
    for server in servers(&world) {
        crate::world::signal(server as u32, libc::SIGKILL);
    }
    eventually("the worker ends", || servers(&world).is_empty());
    assert!(!world.alive(&sleep).is_empty());
    assert_eq!(world.sh("true").code, 0);
    eventually("it ends", || world.alive(&sleep).is_empty());
}
