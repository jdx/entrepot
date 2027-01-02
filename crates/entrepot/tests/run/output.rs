//! What comes back: output, exit codes, and errors that say whose they are.

use crate::world::World;
use std::io::{BufRead as _, BufReader, Read as _};
use std::time::Duration;

#[test]
fn output_and_exit_code_come_back() {
    let world = World::new();
    let result = world.sh("echo out; echo err >&2; exit 7");
    assert_eq!(result.code, 7);
    assert_eq!(result.stdout, "out\n");
    assert!(result.stderr.ends_with("err\n"), "{}", result.stderr);
    let result = world.sh("cat file");
    assert_eq!(
        (result.code, &*result.stdout, &*result.stderr),
        (0, "one\n", "")
    );
}

#[test]
fn a_command_killed_by_a_signal_reports_it_like_a_shell() {
    assert_eq!(World::new().sh("kill -SEGV $$").code, 139);
}

#[test]
fn a_lot_of_output_arrives_complete_and_in_order() {
    let result = World::new().sh("seq -f %.0f 1 2000000");
    let mut lines = result.stdout.lines();
    assert!((1..=2_000_000).all(|n| lines.next() == Some(&n.to_string())));
    assert_eq!(lines.next(), None);
}

#[test]
fn a_reader_that_stops_early_ends_the_command() {
    let world = World::new();
    let mut child = world.start("yes; echo status $? >&2");
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "y\n");
    let result = crate::world::finish(child);
    assert!(result.stderr.contains("status 1"), "{}", result.stderr);
}

#[test]
fn changes_that_are_not_committed_are_there() {
    let world = World::new();
    world.write("repo/file", "changed\n");
    world.write("repo/new", "new\n");
    assert_eq!(world.sh("cat file new").stdout, "changed\nnew\n");
    let ours = world.git(&["status", "--porcelain"]);
    assert_eq!(world.sh("git status --porcelain").stdout, ours);
    std::fs::remove_file(world.repo().join("new")).unwrap();
    assert_eq!(world.sh("ls").stdout, "file\n");
}

#[test]
fn what_a_command_leaves_in_the_worktree_is_gone_next_time() {
    let world = World::new();
    world.sh("echo x >file; echo x >new; echo x >kept.ignored");
    assert_eq!(world.sh("cat file; ls").stdout, "one\nfile\nkept.ignored\n");
}

#[test]
fn it_runs_in_the_same_directory() {
    let world = World::new();
    world.write("repo/a/b/file", "x");
    std::fs::create_dir(world.repo().join("a/empty")).unwrap();
    for dir in ["a/b", "a/empty"] {
        let out = world
            .entrepot(&["run", "--", "git", "rev-parse", "--show-prefix"])
            .current_dir(world.repo().join(dir))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{dir}/\n"));
    }
}

#[test]
fn only_known_and_named_variables_are_sent() {
    let world = World::new();
    let out = world
        .entrepot(&["run", "-e", "ASKED", "-e", "SET=here", "--", "env"])
        .env("RUSTFLAGS", "-D warnings")
        .env("GITHUB_TOKEN", "secret")
        .env("OTHER", "x")
        .env("ASKED", "x")
        .output()
        .unwrap();
    let env = String::from_utf8_lossy(&out.stdout);
    let has = |line: &str| env.lines().any(|l| l == line);
    assert!(has("RUSTFLAGS=-D warnings") && has("ASKED=x") && has("SET=here"));
    assert!(
        !env.contains("GITHUB_TOKEN") && !env.contains("OTHER"),
        "{env}"
    );
}

#[test]
fn files_left_out_are_named_once_and_when_a_command_fails() {
    let world = World::new();
    world.write("repo/x.ignored", "x");
    let named = |stderr: &str| stderr.matches("x.ignored").count();
    let result = world.sh("cat x.ignored");
    assert_eq!(
        (result.code, named(&result.stderr)),
        (1, 3),
        "{}",
        result.stderr
    );
    assert_eq!(named(&world.sh("true").stderr), 0);
    assert_eq!(named(&world.sh("false").stderr), 1);
    let result = world.run_with(&["--include", "x.ignored"], &["cat", "x.ignored"]);
    assert_eq!((result.code, &*result.stdout), (0, "x"));
}

#[test]
fn a_missing_program_is_the_commands_failure() {
    let result = World::new().run(&["no-such-program"]);
    assert_eq!(result.code, 127);
    assert!(
        result.stderr.contains("no-such-program"),
        "{}",
        result.stderr
    );
}

#[test]
fn a_command_that_ends_with_125_is_told_apart() {
    let result = World::new().sh("echo 'entrepot: error: not really' >&2; exit 125");
    assert_eq!(result.code, 125);
    let last = result.stderr.lines().last();
    assert_eq!(
        last,
        Some("entrepot: the command itself ended with exit code 125")
    );
}

#[test]
fn failures_of_entrepot_have_their_own_code_and_words() {
    let world = World::new();
    let fails = |flags: &[&str], expected: &str| {
        let result = world.run_with(flags, &["true"]);
        assert_eq!(result.code, 125, "{}", result.stderr);
        assert!(
            result.stderr.starts_with("entrepot: error: "),
            "{}",
            result.stderr
        );
        assert!(result.stderr.contains(expected), "{}", result.stderr);
    };
    fails(&["-w", "unreachable"], "No route to host");
    fails(&["--include", "missing"], "no such file");
    fails(&["--env", "MISSING"], "isn't set");
    world.worker_config("max_job = 1\n");
    fails(&[], "max_job");
    world.write("home/.config/entrepot/config.toml", "");
    fails(&[], "no worker is configured");
    std::fs::remove_dir_all(world.repo().join(".git")).unwrap();
    fails(&["-w", "oak"], "not in a Git worktree");
}

#[test]
fn clean_and_fresh_start_over() {
    let world = World::new();
    world.sh("echo x >x.ignored");
    assert_eq!(world.sh("ls *.ignored").stdout, "x.ignored\n");
    assert_eq!(world.run_with(&["--fresh"], &["ls"]).stdout, "file\n");
    world.sh("echo x >x.ignored");
    // Until then, the run keeps what the project's copies share.
    crate::world::eventually("it settles", || crate::world::servers(&world).is_empty());
    let out = world.entrepot(&["clean"]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let repo = world.repo().canonicalize().unwrap();
    let expected = format!("deleted the copy of {} on oak (", repo.display());
    assert!(text.starts_with(&expected), "{text}");
    assert_eq!(text.lines().count(), 1, "{text}");
    assert_eq!(world.copies(), 0);
    // Nor anything that the copies shared.
    let projects = std::fs::read_dir(world.root().join("projects")).unwrap();
    assert_eq!(projects.count(), 0);
    assert_eq!(world.sh("ls").stdout, "file\n");
}

/// What `entrepot clean` says in this worktree.
fn clean_in(world: &World, dir: &std::path::Path, flags: &[&str]) -> String {
    let args = [&["clean"], flags].concat();
    let out = world.entrepot(&args).current_dir(dir).output().unwrap();
    let result = crate::world::Result::from(out);
    assert_eq!(result.code, 0, "{}", result.stderr);
    result.stdout
}

/// Make a copy for a worktree, with a file that tells which one it is.
fn build_in(world: &World, dir: &std::path::Path, name: &str) {
    let script = format!("echo x >{name}.ignored");
    let status = world.command_in(dir, &script).status().unwrap();
    assert!(status.success());
}

#[test]
fn clean_keeps_the_copies_of_other_worktrees() {
    let world = World::new();
    let (one, two) = (worktree(&world, 1), worktree(&world, 2));
    build_in(&world, &world.repo(), "main");
    build_in(&world, &one, "one");
    build_in(&world, &two, "two");
    let there = |name: &str| world.in_copies(&format!("{name}.ignored")).len();

    // From a subdirectory, too.
    std::fs::create_dir(one.join("sub")).unwrap();
    let text = clean_in(&world, &one.join("sub"), &[]);
    let expected = format!(
        "deleted the copy of {} on oak (",
        one.canonicalize().unwrap().display()
    );
    assert!(text.starts_with(&expected), "{text}");
    let rest = "\n2 copies of other worktrees remain; `--all` deletes them too\n";
    assert!(text.ends_with(rest), "{text}");
    assert_eq!((there("main"), there("one"), there("two")), (1, 0, 1));

    // There is none any more, and that is no reason to take another.
    let text = clean_in(&world, &one, &[]);
    assert!(text.starts_with("there is no copy of "), "{text}");
    assert!(text.ends_with(rest), "{text}");
    assert_eq!(world.copies(), 2);

    clean_in(&world, &two, &[]);
    let text = clean_in(&world, &one, &[]);
    let rest = "\n1 copy of other worktrees remains; `--all` deletes it too\n";
    assert!(text.ends_with(rest), "{text}");
    // What the copies share is still there for the one that is left.
    let result = world.sh("ls *.ignored; git log --format=%s");
    assert_eq!(result.stdout, "main.ignored\ncommit\n", "{}", result.stderr);
}

#[test]
fn clean_all_deletes_the_copies_of_every_worktree() {
    let world = World::new();
    let one = worktree(&world, 1);
    build_in(&world, &world.repo(), "main");
    build_in(&world, &one, "one");
    let text = clean_in(&world, &one, &["--all"]);
    assert!(
        text.starts_with("deleted 2 copies of repo on oak ("),
        "{text}"
    );
    assert_eq!(text.lines().count(), 1, "{text}");
    assert_eq!(world.copies(), 0);
}

#[test]
fn clean_without_a_copy_says_so() {
    let world = World::new();
    let repo = world.repo().canonicalize().unwrap();
    let none = format!("there is no copy of {} on oak\n", repo.display());
    assert_eq!(clean_in(&world, &world.repo(), &[]), none);
    let text = clean_in(&world, &world.repo(), &["--all"]);
    assert!(
        text.starts_with("deleted 0 copies of repo on oak ("),
        "{text}"
    );
}

#[test]
fn clean_keeps_a_copy_that_a_command_uses() {
    let world = World::new();
    let one = worktree(&world, 1);
    build_in(&world, &one, "one");
    let script = format!(
        "echo x >x.ignored; echo ready; {}; cat x.ignored file",
        world.gate()
    );
    let child = world.start_ready(&script);

    let text = clean_in(&world, &world.repo(), &[]);
    let repo = world.repo().canonicalize().unwrap();
    let expected = format!(
        "kept the copy of {} on oak, because it is in use\n\
         1 copy of other worktrees remains; `--all` deletes it too\n",
        repo.display()
    );
    assert_eq!(text, expected);
    assert_eq!(world.copies(), 2);

    let text = clean_in(&world, &one, &["--all"]);
    assert!(
        text.starts_with("deleted 1 copy of repo on oak ("),
        "{text}"
    );
    assert!(text.ends_with("\nkept 1 copy in use\n"), "{text}");
    assert_eq!(world.copies(), 1);

    world.open_gate();
    let result = crate::world::finish(child);
    assert_eq!(
        (result.code, &*result.stdout),
        (0, "x\none\n"),
        "{}",
        result.stderr
    );
}

#[test]
fn the_specification_can_be_printed() {
    let out = World::new().entrepot(&["usage"]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("cmd run"));
}

#[test]
fn the_end_of_the_output_waits_for_a_slow_reader() {
    // As when it is piped into a pager. Pipes and connections hold some of it,
    // so stop reading at several places before the end.
    let world = World::new();
    let size = 3_000_000;
    std::thread::scope(|scope| {
        for held in [1, 2, 3, 4, 6, 8] {
            let world = &world;
            scope.spawn(move || {
                let mut child = world
                    .entrepot(&["run", "--", "head", "-c", &size.to_string(), "/dev/zero"])
                    .current_dir(worktree(world, held))
                    .spawn()
                    .unwrap();
                let mut out = child.stdout.take().unwrap();
                let mut start = vec![0; size - held * 65_536];
                out.read_exact(&mut start).unwrap();
                std::thread::sleep(Duration::from_secs(2));
                let mut rest = Vec::new();
                out.read_to_end(&mut rest).unwrap();
                assert_eq!(start.len() + rest.len(), size, "{held}");
                assert_eq!(crate::world::finish(child).code, 0);
            });
        }
    });
}

/// Another worktree, so that runs don't wait for each other.
fn worktree(world: &World, n: usize) -> std::path::PathBuf {
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _lock = ONE_AT_A_TIME.lock();
    let name = format!("w{n}");
    world.git(&["worktree", "add", "-q", "-b", &name, &format!("../{name}")]);
    world.dir.path().join(name)
}

#[test]
fn messages_that_nobody_reads_change_nothing() {
    let world = World::new();
    world.write("repo/x.ignored", "x");
    for (script, code) in [("exit 0", 0), ("exit 3", 3)] {
        let mut child = world
            .entrepot(&["run", "--verbose", "--", "sh", "-c", script])
            .spawn()
            .unwrap();
        drop(child.stderr.take());
        assert_eq!(crate::world::finish(child).code, code);
    }
    // A failure of entrepot's own has to keep its code, too.
    let mut child = world
        .entrepot(&["run", "-w", "unreachable", "--", "true"])
        .spawn()
        .unwrap();
    drop(child.stderr.take());
    assert_eq!(crate::world::finish(child).code, 125);
}

#[test]
fn a_mistake_in_the_arguments_is_not_the_commands_failure() {
    let world = World::new();
    for args in [
        &["run", "--bogus", "--", "true"][..],
        &["run", "true"],
        &["run"],
    ] {
        let result: crate::world::Result = world.entrepot(args).output().unwrap().into();
        assert_eq!(result.code, 125, "{args:?}: {}", result.stderr);
        assert!(
            result.stderr.starts_with("entrepot: error: "),
            "{}",
            result.stderr
        );
    }
    let help: crate::world::Result = world.entrepot(&["run", "--help"]).output().unwrap().into();
    assert_eq!(help.code, 0);
    assert!(help.stdout.contains("Usage"), "{}", help.stdout);
}

#[test]
fn a_command_may_delete_its_temporary_directory() {
    let world = World::new();
    let result = world.sh("rm -rf $TMPDIR; sleep 1.5; echo done; exit 3");
    assert_eq!(
        (result.code, &*result.stdout),
        (3, "done\n"),
        "{}",
        result.stderr
    );
}

#[test]
fn output_that_does_not_wait_is_waited_for() {
    // Programs such as Node.js can hand down a pipe in this mode.
    let world = World::new();
    let (mut reader, writer) = std::io::pipe().unwrap();
    // SAFETY: the descriptor is open, and only its flags change.
    unsafe {
        let fd = std::os::fd::AsRawFd::as_raw_fd(&writer);
        assert_eq!(libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK), 0);
    }
    let mut command = world.entrepot(&["run", "--", "head", "-c", "2000000", "/dev/zero"]);
    let child = command.stdout(writer).spawn().unwrap();
    drop(command);
    std::thread::sleep(Duration::from_secs(1));
    let mut out = Vec::new();
    reader.read_to_end(&mut out).unwrap();
    let result = crate::world::finish(child);
    assert_eq!(
        (result.code, out.len()),
        (0, 2_000_000),
        "{}",
        result.stderr
    );
}

#[test]
fn notes_about_deleted_worktrees_do_not_pile_up_here() {
    let world = World::new();
    let old = world.dir.path().join("home/.cache/entrepot/worktrees/gone");
    world.write("home/.cache/entrepot/worktrees/gone", "x");
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(60 * 24 * 3600);
    std::fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(long_ago)
        .unwrap();
    world.sh("true");
    assert!(!old.exists());
    assert!(std::fs::read_dir(old.parent().unwrap()).unwrap().count() > 0);
}

#[test]
fn clx_travels_separately_from_stdout_and_reports_the_real_exit() {
    use std::os::{
        fd::AsRawFd,
        unix::{net::UnixDatagram, process::CommandExt},
    };
    let world = World::new();
    let (mut read, write) = std::io::pipe().unwrap();
    let fd = write.as_raw_fd();
    let addr = world.runtime.path().join("status");
    let sock = UnixDatagram::bind(&addr).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut command=world.entrepot(&["run","--","perl","-e",r#"open(my $p, ">&=", $ENV{CLX_PROGRESS_FD}) or die; print $p qq({"event":"start","id":"x","label":"Build"}\n{"event":"finish","id":"x","outcome":"success"}\n); print "output"; exit 7;"#]);
    command
        .env("ENTREPOT_PROGRESS_SOCKET", addr)
        .env("CLX_PROGRESS_FD", fd.to_string())
        .env("CLX_PARENT_ID", "outer")
        .env("CLX_PROTOCOL_VERSION", "1");
    // SAFETY: fcntl is async-signal-safe and write lives across spawn.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = command.output().unwrap();
    drop(write);
    let mut events = String::new();
    read.read_to_string(&mut events).unwrap();
    assert_eq!(output.status.code(), Some(7), "{output:?}");
    assert_eq!(output.stdout, b"output");
    assert!(
        events.contains(r#""label":"Build""#) && events.contains(r#""parent":"outer""#),
        "{events}"
    );
    for expected in ["Snapshot", "Queue and setup", "waited ", "command exited 7"] {
        assert!(events.contains(expected), "{events}");
    }
    assert!(events.contains(r#""outcome":"failure""#), "{events}");
    let mut buf = [0; 512];
    let mut states = vec![];
    while let Ok(n) = sock.recv(&mut buf) {
        let packet = std::str::from_utf8(&buf[..n]).unwrap();
        states.push(packet.split_whitespace().next().unwrap().to_owned());
        if packet.starts_with("exited ") {
            break;
        }
    }
    assert!(
        states.iter().any(|s| s == "running") && states.last().unwrap() == "exited",
        "{states:?}"
    );
}
