//! Commands end when they should, whatever happens to either side.

use crate::world::{World, eventually, finish, processes, signal};
use std::io::{BufRead as _, BufReader};
use std::os::unix::process::ExitStatusExt as _;
use std::process::Child;
use std::time::{Duration, Instant};

/// A number of seconds that no other test uses, to recognise a `sleep` by.
fn unique() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("86{}{n:02}", std::process::id())
}

/// Start a command that says when it is ready.
fn start(world: &World, script: &str) -> Child {
    let mut child = world.start(script);
    let mut line = String::new();
    // Left open: closing it would tell the command to stop.
    let mut out = BufReader::new(child.stdout.take().unwrap());
    out.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    child.stdout = Some(out.into_inner());
    child
}

/// Processes that hide: without the environment, in a session of their own,
/// and with a parent that is gone.
fn hiding(sleep: &str) -> String {
    format!(
        "sleep {sleep} & env -i setsid sleep {sleep} & (setsid sh -c 'sleep {sleep} & sleep {sleep}' &)
         echo ready; sleep {sleep}"
    )
}

#[test]
fn an_interrupt_ends_the_command() {
    for number in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let world = World::new();
        let sleep = unique();
        let child = start(&world, &hiding(&sleep));
        assert!(world.alive(&sleep).len() >= 5);
        let begin = Instant::now();
        signal(child.id(), number);
        assert_eq!(finish(child).code, 128 + number);
        assert!(begin.elapsed() < Duration::from_secs(3));
        eventually("all processes end", || world.alive(&sleep).is_empty());
    }
}

#[test]
fn a_command_may_handle_the_interrupt() {
    let world = World::new();
    let child = start(
        &world,
        "trap 'echo bye; exit 3' INT; echo ready; while :; do sleep 0.1; done",
    );
    signal(child.id(), libc::SIGINT);
    let result = finish(child);
    assert_eq!((result.code, &*result.stdout), (3, "bye\n"));
}

#[test]
fn a_command_that_ignores_the_interrupt_is_killed() {
    let world = World::new();
    let sleep = unique();
    let child = start(
        &world,
        &format!("trap '' INT TERM; echo ready; sleep {sleep}"),
    );
    let begin = Instant::now();
    signal(child.id(), libc::SIGINT);
    assert_eq!(finish(child).code, 137);
    let took = begin.elapsed();
    assert!((4..8).contains(&took.as_secs()), "{took:?}");
    eventually("it ends", || world.alive(&sleep).is_empty());

    // A second interrupt doesn't wait.
    let child = start(
        &world,
        &format!("trap '' INT TERM; echo ready; sleep {sleep}"),
    );
    let begin = Instant::now();
    signal(child.id(), libc::SIGINT);
    std::thread::sleep(Duration::from_millis(200));
    signal(child.id(), libc::SIGINT);
    assert!(finish(child).code >= 128);
    assert!(begin.elapsed() < Duration::from_secs(3));
    eventually("it ends", || world.alive(&sleep).is_empty());
}

#[test]
fn killing_entrepot_ends_the_command() {
    let world = World::new();
    let sleep = unique();
    let mut child = start(&world, &hiding(&sleep));
    signal(child.id(), libc::SIGKILL);
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGKILL));
    eventually("all processes end", || world.alive(&sleep).is_empty());
    assert_eq!(world.sh("echo fine").stdout, "fine\n");
}

/// The process that serves this world's connection.
fn server(world: &World) -> u32 {
    let root = world.root().display().to_string();
    let found = processes(|cmdline| cmdline.contains(&root) && cmdline.contains("worker"));
    assert_eq!(found.len(), 1);
    found[0] as u32
}

#[test]
fn a_connection_that_goes_silent_ends_the_command() {
    // Nothing closes here, as when a cable is pulled.
    let world = World::new();
    let sleep = unique();
    let mut child = start(&world, &hiding(&sleep));
    signal(child.id(), libc::SIGSTOP);
    eventually("all processes end", || world.alive(&sleep).is_empty());
    signal(child.id(), libc::SIGKILL);
    child.wait().unwrap();
}

#[test]
fn a_worker_that_goes_silent_is_reported() {
    let world = World::new();
    let sleep = unique();
    let child = start(&world, &hiding(&sleep));
    let server = server(&world);
    signal(server, libc::SIGSTOP);
    let result = finish(child);
    assert_eq!(result.code, 125);
    assert!(
        result.stderr.contains("stopped answering"),
        "{}",
        result.stderr
    );
    signal(server, libc::SIGCONT);
    eventually("all processes end", || world.alive(&sleep).is_empty());
}

#[test]
fn a_worker_process_that_dies_is_reported_and_cleaned_up_after() {
    let world = World::new();
    // One slot, so that the next run proves that the dead one gave it up.
    world.worker_config("max_jobs = 1\nmin_free = '1MiB'\nmin_free_memory = '1MiB'");
    let sleep = unique();
    let child = start(
        &world,
        &format!("sleep {sleep} & echo ready; sleep {sleep}"),
    );
    signal(server(&world), libc::SIGKILL);
    let result = finish(child);
    assert_eq!(result.code, 125);
    assert!(
        result.stderr.contains("lost the connection"),
        "{}",
        result.stderr
    );
    assert_eq!(world.sh("echo fine").stdout, "fine\n");
    assert_eq!(world.alive(&sleep), [] as [i32; 0]);
}

#[test]
fn two_runs_in_one_worktree_each_see_their_own_snapshot() {
    let world = World::new();
    let first = start(&world, "echo ready; sleep 1; cat file");
    world.write("repo/file", "two\n");
    let second = world.start("cat file");
    world.write("repo/file", "three\n");
    let (first, second) = (finish(first), finish(second));
    assert_eq!(first.stdout, "one\n");
    // It may have looked just after the second write.
    assert!(["two\n", "three\n"].contains(&&*second.stdout));
    assert!(
        second
            .stderr
            .contains("waiting for another run in this worktree"),
        "{}",
        second.stderr
    );
    assert_eq!(world.copies(), 1);
}

#[test]
fn runs_in_other_worktrees_go_on_at_the_same_time_up_to_the_limit() {
    let world = World::new();
    world.git(&["worktree", "add", "-q", "-b", "other", "../other"]);
    let other = |world: &World| {
        let mut command = world.entrepot(&["run", "--", "echo", "other"]);
        command.current_dir(world.dir.path().join("other"));
        command
    };
    let first = start(&world, "echo ready; sleep 2");
    let out = other(&world).output().unwrap();
    assert!(!String::from_utf8_lossy(&out.stderr).contains("waiting"));
    assert_eq!(finish(first).code, 0);

    world.worker_config("max_jobs = 1\nmin_free = '1MiB'\nmin_free_memory = '1MiB'");
    let first = start(&world, "echo ready; sleep 2");
    let out = other(&world).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("waiting for a free slot (1 running)"),
        "{stderr}"
    );
    assert_eq!(out.stdout, b"other\n");
    assert_eq!(finish(first).code, 0);
}

#[test]
fn a_run_that_waits_can_be_interrupted() {
    let world = World::new();
    let mut first = start(&world, "echo ready; sleep 60");
    let mut second = world.start("echo never");
    let mut err = BufReader::new(second.stderr.take().unwrap());
    let mut line = String::new();
    while !line.contains("waiting") {
        line.clear();
        assert_ne!(err.read_line(&mut line).unwrap(), 0);
    }
    let begin = Instant::now();
    signal(second.id(), libc::SIGINT);
    let result = finish(second);
    assert_eq!((result.code, &*result.stdout), (130, ""));
    assert!(begin.elapsed() < Duration::from_secs(2));
    first.kill().unwrap();
    first.wait().unwrap();
}

#[test]
fn background_processes_do_not_delay_the_result_and_end_when_the_copy_is_needed() {
    let world = World::new();
    let sleep = unique();
    let begin = Instant::now();
    let result = world.sh(&format!("setsid sleep {sleep} & echo done"));
    assert_eq!((result.code, &*result.stdout), (0, "done\n"));
    assert!(begin.elapsed() < Duration::from_secs(5));
    assert_eq!(world.alive(&sleep).len(), 1);
    assert_eq!(world.sh("echo next").stdout, "next\n");
    assert_eq!(world.alive(&sleep), [] as [i32; 0]);
}

#[test]
fn nothing_stays_in_the_temporary_directory() {
    let world = World::new();
    let result = world.sh("echo x >$TMPDIR/file; mkdir -p $TMPDIR/a/b; echo $TMPDIR");
    let dir = std::path::PathBuf::from(result.stdout.trim_end());
    assert!(dir.is_absolute() && dir != std::env::temp_dir());
    eventually("it is deleted", || !dir.exists());
}
