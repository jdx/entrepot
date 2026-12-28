//! What comes back: output, exit codes, and errors that say whose they are.

use crate::world::World;
use std::io::{BufRead as _, BufReader};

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
    let result = World::new().sh("seq 1 2000000");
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
    let out = world.entrepot(&["clean"]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.starts_with("deleted 1 copy of repo on oak"), "{text}");
    assert_eq!(world.copies(), 0);
    assert_eq!(world.sh("ls").stdout, "file\n");
}

#[test]
fn the_specification_can_be_printed() {
    let out = World::new().entrepot(&["usage"]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("cmd run"));
}
