//! `entrepot hold`: a command here that takes a slot there.

use crate::world::{World, eventually, finish, read_until, servers, signal, wait_ready};
use std::process::Child;

fn one_slot() -> World {
    let world = World::new();
    world.worker_config("min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_jobs = 1\n");
    world
}

fn hold(world: &World, flags: &[&str], script: &str) -> Child {
    let args = [&["hold"], flags, &["--", "sh", "-c", script]].concat();
    world.entrepot(&args).spawn().unwrap()
}

#[test]
fn a_run_waits_for_the_slot_that_is_held() {
    let world = one_slot();
    let gate = world.gate();
    let mut first = hold(
        &world,
        &[],
        &format!("echo ready; {gate}; echo $WORKER_HOME; exit 7"),
    );
    wait_ready(&mut first);
    let mut second = world.start("echo fine");
    let (_, _err) = read_until(&mut second, "waiting for a free slot (1 running)");
    world.open_gate();
    let first = finish(first);
    // It ran here, and nothing was copied for it.
    let here = world.dir.path().join("worker").display().to_string();
    assert_eq!((first.code, first.stdout.trim()), (7, &*here));
    assert_eq!(finish(second).stdout, "fine\n");
}

#[test]
fn one_that_goes_first_overtakes_what_waits() {
    let world = one_slot();
    let gate = world.gate();
    let mut busy = hold(&world, &[], &format!("echo ready; {gate}"));
    wait_ready(&mut busy);
    let log = world.dir.path().join("log").display().to_string();
    let mut usual = hold(&world, &[], &format!("echo usual >>'{log}'"));
    let (_, _err1) = read_until(&mut usual, "waiting for a free slot");
    let mut first = hold(&world, &["--first"], &format!("echo first >>'{log}'"));
    let (_, _err2) = read_until(&mut first, "waiting for a free slot");
    world.open_gate();
    for child in [busy, usual, first] {
        assert_eq!(finish(child).code, 0);
    }
    assert_eq!(std::fs::read_to_string(log).unwrap(), "first\nusual\n");
}

#[test]
fn a_signal_reaches_the_command_and_the_slot_is_given_back() {
    let world = one_slot();
    let mut child = hold(
        &world,
        &[],
        "trap 'exit 9' TERM; echo ready; while :; do sleep 0.05; done",
    );
    wait_ready(&mut child);
    signal(child.id(), libc::SIGTERM);
    assert_eq!(finish(child).code, 9);
    let mut child = hold(&world, &[], "echo ready; exec sleep 60");
    wait_ready(&mut child);
    signal(child.id(), libc::SIGHUP);
    assert_eq!(finish(child).code, 128 + libc::SIGHUP);
    assert_eq!(world.sh("echo fine").stdout, "fine\n");
}

#[test]
fn a_lost_connection_does_not_end_the_command() {
    let world = one_slot();
    let gate = world.gate();
    let mut child = hold(&world, &[], &format!("echo ready; {gate}; exit 3"));
    wait_ready(&mut child);
    for server in servers(&world) {
        signal(server as u32, libc::SIGKILL);
    }
    let (_, _err) = read_until(&mut child, "warning: lost the connection to worker `oak`");
    world.open_gate();
    assert_eq!(finish(child).code, 3);
}

#[test]
fn it_says_that_nothing_started() {
    let world = one_slot();
    let gate = world.gate();
    let mut busy = hold(&world, &[], &format!("echo ready; {gate}"));
    wait_ready(&mut busy);
    let flags = ["--max-wait", "1", "--not-started", "75"];
    let result = finish(hold(&world, &flags, "echo never"));
    assert_eq!((result.code, &*result.stdout), (75, ""));
    assert!(result.stderr.contains("gave up after"), "{}", result.stderr);
    world.open_gate();
    assert_eq!(finish(busy).code, 0);
    let mut missing = world.entrepot(&["hold", "--not-started", "75", "--", "no-such-program"]);
    let result = finish(missing.spawn().unwrap());
    assert_eq!(result.code, 127, "{}", result.stderr);
    let queue = world.root().join("queue");
    eventually("no ticket is left", || {
        std::fs::read_dir(&queue).unwrap().next().is_none()
    });
}
