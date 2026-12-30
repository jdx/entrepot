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
    let gate = world.gate();
    let script = format!("trap 'exit 9' TERM; echo ready; {gate}");
    let mut child = hold(&world, &[], &script);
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
fn an_interrupt_while_it_waits_is_not_a_failure() {
    let world = one_slot();
    let gate = world.gate();
    let mut busy = hold(&world, &[], &format!("echo ready; {gate}"));
    wait_ready(&mut busy);
    let before = servers(&world);
    for ssh_goes_first in [false, true] {
        let mut waiting = hold(&world, &["--not-started", "75"], "echo never");
        let (_, mut err) = read_until(&mut waiting, "waiting for a free slot");
        if ssh_goes_first {
            let server = servers(&world).into_iter().find(|s| !before.contains(s));
            signal(server.unwrap() as u32, libc::SIGKILL);
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        signal(waiting.id(), libc::SIGINT);
        let result = finish(waiting);
        assert_eq!((result.code, &*result.stdout), (130, ""));
        let mut rest = String::new();
        std::io::Read::read_to_string(&mut err, &mut rest).unwrap();
        assert!(!rest.contains("error"), "{rest}");
        eventually("the worker notices", || servers(&world) == before);
    }
    world.open_gate();
    assert_eq!(finish(busy).code, 0);
}

#[test]
fn an_exit_code_that_could_be_entrepots_is_explained() {
    let world = one_slot();
    let result = finish(hold(&world, &[], "exit 125"));
    assert_eq!(result.code, 125);
    let said = "the command itself ended with exit code 125";
    assert!(result.stderr.contains(said), "{}", result.stderr);
}

#[test]
fn the_exit_code_counts_even_if_ended_processes_are_ignored() {
    let world = one_slot();
    let mut command = world.entrepot(&["hold", "--", "sh", "-c", "exit 7"]);
    // SAFETY: only an async-signal-safe call.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(&mut command, || {
            libc::signal(libc::SIGCHLD, libc::SIG_IGN);
            Ok(())
        });
    }
    let result = finish(command.spawn().unwrap());
    assert_eq!(result.code, 7, "{}", result.stderr);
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
