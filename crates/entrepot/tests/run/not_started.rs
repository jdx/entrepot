//! `--not-started`: a caller may run the command itself, so that code must
//! never be used once the command may have started.

use crate::world::{World, eventually, finish, read_until, servers, signal};
use std::io::Read as _;
use std::path::Path;

fn size(path: &Path) -> u64 {
    match std::fs::read_dir(path) {
        Ok(entries) => entries.flatten().map(|entry| size(&entry.path())).sum(),
        Err(_) => std::fs::metadata(path).map_or(0, |file| file.len()),
    }
}

const FLAGS: [&str; 2] = ["--not-started", "75"];

#[test]
fn a_worker_that_cannot_be_reached_started_nothing() {
    let world = World::new();
    let flags = [&FLAGS[..], &["--worker", "unreachable"]].concat();
    let result = world.run_with(&flags, &["true"]);
    assert_eq!(result.code, 75, "{}", result.stderr);
    assert!(result.stderr.contains("No route to host"));
    // Nor did one that isn't configured.
    world.write("home/.config/entrepot/config.toml", "");
    let result = world.run_with(&FLAGS, &["true"]);
    assert_eq!(result.code, 75, "{}", result.stderr);
    let result = world.run_with(&["--not-started", "0"], &["true"]);
    assert_eq!(result.code, 125, "{}", result.stderr);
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
    let large = std::fs::File::create(world.repo().join("large")).unwrap();
    large.set_len(1 << 30).unwrap();
    let args = ["run", "--not-started", "75", "--", "touch", "started"];
    let mut child = world.entrepot(&args).spawn().unwrap();
    // It is read in full first, which takes a busy machine a while.
    let (_, mut err) = read_until(&mut child, "sending ");
    let projects = world.root().join("projects");
    eventually("it is being sent", || size(&projects) > 1 << 20);
    for server in servers(&world) {
        signal(server as u32, libc::SIGKILL);
    }
    let mut stderr = String::new();
    err.read_to_string(&mut stderr).unwrap();
    let result = finish(child);
    assert_eq!(result.code, 75, "{stderr}");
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
