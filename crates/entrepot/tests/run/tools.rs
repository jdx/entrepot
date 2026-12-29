//! Projects that use mise, with a stand-in for it on the worker.

use crate::world::{World, eventually, finish, servers, signal, wait_ready};
use std::fs;
use std::os::unix::fs::PermissionsExt as _;

/// Writes down how it is called. Like the real one, it fails with 1 when the
/// program that it should start doesn't exist.
const MISE: &str = r#"#!/bin/sh
echo "$*" >>"$HOME/calls"
if [ "$1" = install ] && [ -e "$HOME/repairable" ]; then rm "$HOME/unusable" "$HOME/repairable"; fi
[ "$1" = exec ] || { [ ! -e "$HOME/broken" ]; exit; }
[ ! -e "$HOME/large" ] || { head -c 30000000 /dev/zero >"$TMPDIR/large"; echo ready; sleep 61.25; }
[ ! -e "$HOME/slow" ] || { trap 'exit 1' INT; echo ready; while :; do sleep 0.1; done; }
[ ! -e "$HOME/locked" ] || chmod "$(cat "$HOME/locked")" ../..
[ ! -e "$HOME/locked-once" ] || { rm "$HOME/locked-once"; chmod 555 ../..; }
[ ! -e "$HOME/background-once" ] || { rm "$HOME/background-once"; sleep 61.125 >/dev/null 2>&1 & exit 1; }
[ ! -e "$HOME/background" ] || { sleep 61.375 >/dev/null 2>&1 & exit 1; }
[ ! -e "$HOME/unusable" ] || { echo "mise: a tool is missing" >&2; exit 1; }
shift 2
command -v "$1" >/dev/null || { echo "mise: no $1" >&2; exit 1; }
FROM_MISE=yes exec "$@"
"#;

fn world() -> World {
    let world = World::new();
    world.write("worker/.local/bin/mise", MISE);
    let mise = world.dir.path().join("worker/.local/bin/mise");
    fs::set_permissions(mise, fs::Permissions::from_mode(0o755)).unwrap();
    world.write("repo/mise.toml", "[tools]\n");
    world
}

fn calls(world: &World) -> Vec<String> {
    let calls = fs::read_to_string(world.dir.path().join("worker/calls"));
    calls
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn tools_are_installed_once_and_used() {
    let world = world();
    for _ in 0..2 {
        assert_eq!(world.sh("echo $FROM_MISE").stdout, "yes\n");
    }
    let calls = calls(&world);
    assert_eq!(calls[..2], ["trust --all", "install --yes"]);
    assert_eq!(calls.iter().filter(|c| c.starts_with("install")).count(), 1);
}

#[test]
fn a_missing_program_is_explained() {
    let world = world();
    for command in [&["no-such-program"][..], &["sh", "-c", "no-such-program"]] {
        let result = world.run(command);
        assert_eq!(result.code, 127, "{}", result.stderr);
        for expected in ["no-such-program", "mise.toml"] {
            assert!(result.stderr.contains(expected), "{}", result.stderr);
        }
    }
    world.write("repo/not-executable", "");
    assert_eq!(world.run(&["./not-executable"]).code, 126);
}

#[test]
fn a_closed_pipe_ends_a_command_as_usual() {
    let result = world().sh("yes | head -1; yes 2>&1 | head -1");
    assert_eq!((result.code, &*result.stdout), (0, "y\ny\n"));
}

#[test]
fn mise_forgets_the_copies_that_were_deleted() {
    let world = world();
    world.sh("true");
    let prune = |world: &World| calls(world).iter().any(|c| c.contains("prune --configs"));
    assert!(!prune(&world));
    let cleaned = world.entrepot(&["clean"]).output().unwrap();
    assert!(cleaned.status.success());
    eventually("mise is told", || prune(&world));
}

#[test]
fn mise_is_told_even_when_the_disk_is_full() {
    use std::os::unix::fs::PermissionsExt as _;
    // Nothing can be created then: no ticket, and no record of the disk use.
    for ticket in [true, false] {
        let world = world();
        world.sh("true");
        eventually("it settles", || servers(&world).is_empty());
        let queue = world.root().join("queue");
        if ticket {
            fs::set_permissions(&queue, fs::Permissions::from_mode(0o555)).unwrap();
        } else {
            let record = world.root().join("disk");
            let _ = fs::remove_file(&record);
            fs::create_dir(&record).unwrap();
        }
        assert!(world.entrepot(&["clean"]).status().unwrap().success());
        eventually("it settles", || servers(&world).is_empty());
        let told = calls(&world).iter().any(|c| c.contains("prune --configs"));
        fs::set_permissions(&queue, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(told, "{ticket}");
    }
}

#[test]
fn mise_is_asked_again_when_it_could_not_forget() {
    let world = world();
    world.sh("true");
    eventually("it settles", || servers(&world).is_empty());
    let prunes = || {
        let calls = calls(&world);
        calls
            .iter()
            .filter(|c| c.contains("prune --configs"))
            .count()
    };
    world.write("worker/broken", "");
    assert!(world.entrepot(&["clean"]).status().unwrap().success());
    eventually("it settles", || servers(&world).is_empty());
    assert_eq!(prunes(), 1);
    fs::remove_file(world.dir.path().join("worker/broken")).unwrap();
    // Once it worked, there is nothing more to do.
    for _ in 0..2 {
        assert_eq!(world.sh("true").code, 0);
        eventually("it settles", || servers(&world).is_empty());
        assert_eq!(prunes(), 2);
    }
}

#[test]
fn a_missing_program_gives_the_same_code_when_nobody_reads_the_message() {
    // As a launcher starts it, with standard error closed at the other end.
    let (read, write) = std::io::pipe().unwrap();
    drop(read);
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_entrepot"))
        .args(["launch", "--", "no-such-program"])
        .stderr(write)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(127));
}

#[test]
fn a_failure_of_mise_is_not_the_commands() {
    let world = world();
    assert_eq!(world.sh("true").code, 0);
    world.write("worker/unusable", "");
    for (flags, code) in [(&[][..], 125), (&["--not-started", "75"][..], 75)] {
        let result = world.run_with(flags, &["touch", "started"]);
        assert_eq!(result.code, code, "{}", result.stderr);
        for expected in ["mise: a tool is missing", "the command was not started"] {
            assert!(result.stderr.contains(expected), "{}", result.stderr);
        }
    }
    // Nor is a failure to install them again.
    world.write("worker/broken", "");
    let result = world.run_with(&["--not-started", "75"], &["touch", "started"]);
    assert_eq!(result.code, 75, "{}", result.stderr);
    assert!(world.in_copies("started").is_empty());
}

#[test]
fn tools_that_were_deleted_are_installed_again() {
    let world = world();
    assert_eq!(world.sh("true").code, 0);
    world.write("worker/unusable", "");
    world.write("worker/repairable", "");
    let result = world.sh("echo $FROM_MISE; ls -A \"$TMPDIR\"; exit 3");
    assert_eq!(
        (result.code, &*result.stdout),
        (3, "yes\n"),
        "{}",
        result.stderr
    );
    let calls = calls(&world);
    assert_eq!(calls.iter().filter(|c| c.starts_with("install")).count(), 2);
}

#[test]
fn a_command_cannot_look_as_if_it_had_not_started() {
    let world = world();
    let script = "touch \"$TMPDIR/waiting\" waiting; exit 3";
    let result = world.run_with(&["--not-started", "75"], &["sh", "-c", script]);
    assert_eq!(result.code, 3, "{}", result.stderr);
    assert!(!result.stderr.contains("trying again"), "{}", result.stderr);
}

#[test]
fn a_run_that_is_stopped_before_the_command_started_did_not_start_it() {
    let world = world();
    world.worker_config("min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_run_size = '10MiB'\n");
    world.write("worker/large", "");
    let result = world.run_with(&["--not-started", "75"], &["touch", "started"]);
    assert_eq!(result.code, 75, "{}", result.stderr);
    for expected in ["the command was not started", "max_run_size"] {
        assert!(result.stderr.contains(expected), "{}", result.stderr);
    }
    fs::remove_file(world.dir.path().join("worker/large")).unwrap();
    // An interrupt is still reported as one, not as what mise made of it.
    world.write("worker/slow", "");
    let args = ["run", "--not-started", "75", "--", "touch", "started"];
    let mut child = world.entrepot(&args).spawn().unwrap();
    wait_ready(&mut child);
    signal(child.id(), libc::SIGINT);
    let result = finish(child);
    assert_eq!(result.code, 130, "{}", result.stderr);
    assert!(world.in_copies("started").is_empty());
}

#[test]
fn a_command_does_not_start_after_the_worker_gave_up_on_it() {
    let dir = tempfile::tempdir().unwrap();
    let launch = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_entrepot"))
            .args(["launch", "--waiting", "waiting", "--", "touch", "started"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .code()
    };
    // The worker deleted the file first.
    assert_eq!(launch(), Some(126));
    assert!(!dir.path().join("started").exists());
    fs::write(dir.path().join("waiting"), "").unwrap();
    assert_eq!(launch(), Some(0));
    assert!(dir.path().join("started").exists());
    assert!(!dir.path().join("waiting").exists());
}

#[test]
fn a_command_that_the_launcher_refused_has_no_result() {
    // Without permission to look into the directory, nobody can tell.
    for (mode, code) in [("555", 75), ("000", 125)] {
        let world = world();
        assert_eq!(world.sh("true").code, 0);
        // Tidying up makes the directory writable again.
        eventually("it settles", || servers(&world).is_empty());
        let git = world.in_copies(".git");
        let copy = git[0].ancestors().nth(3).unwrap();
        world.write("worker/locked", mode);
        let result = world.run_with(&["--not-started", "75"], &["touch", "started"]);
        fs::set_permissions(copy, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(result.code, code, "{}", result.stderr);
        assert!(world.in_copies("started").is_empty());
    }
}

#[test]
fn another_try_has_the_temporary_directory() {
    let world = world();
    assert_eq!(world.sh("true").code, 0);
    eventually("it settles", || servers(&world).is_empty());
    world.write("worker/locked-once", "");
    let result = world.sh("touch \"$TMPDIR/file\" && exit 3");
    assert_eq!(result.code, 3, "{}", result.stderr);
    assert!(result.stderr.contains("trying again"), "{}", result.stderr);
}

#[test]
fn nothing_of_mise_goes_on_when_the_command_did_not_start() {
    let world = world();
    world.write("worker/background", "");
    let result = world.run_with(&["--not-started", "75"], &["true"]);
    assert_eq!(result.code, 75, "{}", result.stderr);
    assert!(world.alive("61.375").is_empty());
}

#[test]
fn a_process_that_mise_left_does_not_prevent_another_try() {
    let world = world();
    world.write("worker/background-once", "");
    let result = world.sh("exit 3");
    assert_eq!(result.code, 3, "{}", result.stderr);
    assert!(world.alive("61.125").is_empty());
}
