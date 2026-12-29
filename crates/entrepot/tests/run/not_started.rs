//! `--not-started`: a caller may run the command itself, so that code must
//! never be used once the command may have started.

use crate::world::{World, finish, servers, signal};

const FLAGS: [&str; 2] = ["--not-started", "75"];

#[test]
fn a_worker_that_cannot_be_reached_started_nothing() {
    let world = World::new();
    let flags = [&FLAGS[..], &["--worker", "unreachable"]].concat();
    let result = world.run_with(&flags, &["true"]);
    assert_eq!(result.code, 75, "{}", result.stderr);
    assert!(result.stderr.contains("No route to host"));
    let result = world.run_with(&["--worker", "unreachable"], &["true"]);
    assert_eq!(result.code, 125, "{}", result.stderr);
}

#[test]
fn a_run_gives_up_waiting_when_told_to() {
    let world = World::new();
    let gate = world.gate();
    let first = world.start_ready(&format!("echo ready; {gate}"));
    let flags = [&FLAGS[..], &["--max-wait", "1"]].concat();
    // The same worktree, so the copy is taken.
    let result = world.run_with(&flags, &["touch", "started"]);
    assert_eq!(result.code, 75, "{}", result.stderr);
    assert!(
        result
            .stderr
            .contains("gave up after waiting 1 seconds for another run"),
        "{}",
        result.stderr
    );
    // Another worktree, so all slots are taken.
    world.worker_config("min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_jobs = 1\n");
    let other = world.dir.path().join("other");
    world.git(&["worktree", "add", "-q", other.to_str().unwrap()]);
    let args = [&["run"], &flags[..], &["--", "touch", "started"]].concat();
    let result = world
        .entrepot(&args)
        .current_dir(&other)
        .output()
        .unwrap()
        .into();
    let crate::world::Result { code, stderr, .. } = result;
    assert_eq!(code, 75, "{stderr}");
    assert!(
        stderr.contains("gave up after waiting 1 seconds"),
        "{stderr}"
    );
    world.open_gate();
    assert_eq!(finish(first).code, 0);
    assert!(world.in_copies("started").is_empty());
    // The one that gave up left nothing in the way.
    assert_eq!(world.run_with(&flags, &["true"]).code, 0);
}

#[test]
fn a_command_that_started_may_have_done_something() {
    let world = World::new();
    let sleep = "echo ready; sleep 61.75";
    let mut entrepot = world.entrepot(&["run", "--not-started", "75", "--", "sh", "-c", sleep]);
    let mut child = entrepot.spawn().unwrap();
    crate::world::wait_ready(&mut child);
    for server in servers(&world) {
        signal(server as u32, libc::SIGKILL);
    }
    let result = finish(child);
    assert_eq!(result.code, 125, "{}", result.stderr);
    assert_eq!(world.sh("echo fine").stdout, "fine\n");
}

#[test]
fn a_connection_lost_while_sending_started_nothing() {
    let world = World::new();
    // Too much for the buffers on the way, so it is still being sent.
    std::fs::write(world.repo().join("large"), vec![7; 300 << 20]).unwrap();
    let args = ["run", "--not-started", "75", "--", "touch", "started"];
    let child = world.entrepot(&args).spawn().unwrap();
    crate::world::eventually("it is being sent", || !servers(&world).is_empty());
    for server in servers(&world) {
        signal(server as u32, libc::SIGKILL);
    }
    let result = finish(child);
    assert_eq!(result.code, 75, "{}", result.stderr);
    assert!(world.in_copies("started").is_empty());
}

#[test]
fn the_commands_own_result_is_not_changed() {
    let world = World::new();
    for code in [0, 3, 127] {
        let result = world.run_with(&FLAGS, &["sh", "-c", &format!("exit {code}")]);
        assert_eq!(result.code, code, "{}", result.stderr);
    }
}
