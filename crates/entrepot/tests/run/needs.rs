//! `--needs`: finding a worker by its system.

use crate::world::{World, finish, read_until, wait_ready};
use std::path::Path;

/// The stand-in for `ssh` reaches the same machine for each, so they differ in
/// their directory.
const CONFIG: &str = "worker = 'oak'\n\
    [workers.elm]\nsystem = 'macos'\nroot = '~/elm'\n\
    [workers.ash]\nsystem = 'macos'\nroot = '~/ash'\n";

fn configure(world: &World, text: &str) {
    world.write("home/.config/entrepot/config.toml", text);
}

/// Run something in `dir` and return which worker it was.
fn used(world: &World, dir: &Path) -> String {
    let mut command = world.entrepot(&["run", "--needs", "macos", "--", "pwd"]);
    let result = crate::world::Result::from(command.current_dir(dir).output().unwrap());
    assert_eq!(result.code, 0, "{}", result.stderr);
    let home = world.dir.path().join("worker").canonicalize().unwrap();
    let path = Path::new(result.stdout.trim()).strip_prefix(home).unwrap();
    path.iter().next().unwrap().to_str().unwrap().to_owned()
}

#[test]
fn a_new_worktree_goes_where_the_fewest_runs_are_and_stays() {
    let world = World::new();
    configure(&world, CONFIG);
    for (number, busy) in ["ash", "elm", "ash", "elm"].into_iter().enumerate() {
        let gate = world.gate();
        let script = format!("echo ready; {gate}");
        let args = ["run", "--worker", busy, "--", "sh", "-c", &script];
        let mut first = world.entrepot(&args).spawn().unwrap();
        wait_ready(&mut first);
        let name = format!("other{number}");
        world.git(&["worktree", "add", "-q", &format!("../{name}")]);
        let dir = world.dir.path().join(name);
        let used_first = used(&world, &dir);
        assert_ne!(used_first, busy);
        world.open_gate();
        assert_eq!(finish(first).code, 0);
        // Its build output is there, whoever is busy now.
        let gate = world.gate();
        let script = format!("echo ready; {gate}");
        let args = ["run", "--worker", &used_first, "--", "sh", "-c", &script];
        let mut second = world.entrepot(&args).spawn().unwrap();
        wait_ready(&mut second);
        assert_eq!(used(&world, &dir), used_first);
        world.open_gate();
        assert_eq!(finish(second).code, 0);
    }
}

#[test]
fn another_worker_takes_over_from_one_that_cannot_be_reached() {
    let world = World::new();
    configure(&world, CONFIG);
    let first = used(&world, &world.repo());
    let gone = format!("root = '~/{first}'");
    configure(
        &world,
        &CONFIG.replace(&gone, &format!("{gone}\nhost = 'unreachable'")),
    );
    let mut child = world
        .entrepot(&["run", "--needs", "macos", "--", "pwd"])
        .spawn()
        .unwrap();
    let (said, _err) = read_until(&mut child, "trying another worker");
    assert!(
        said.contains(&format!("could not reach worker `{first}`")),
        "{said}"
    );
    assert_eq!(finish(child).code, 0);
    let second = used(&world, &world.repo());
    assert_ne!(second, first);
    // With nobody else to ask, it is a failure.
    let args = ["run", "--needs", "macos", "--worker", &first, "--", "true"];
    let result = finish(world.entrepot(&args).spawn().unwrap());
    assert_eq!(result.code, 125, "{}", result.stderr);
}

#[test]
fn a_system_that_no_worker_has_is_an_error() {
    let world = World::new();
    let result = world.run_with(&["--needs", "macos"], &["true"]);
    assert_eq!(result.code, 125);
    assert!(
        result.stderr.contains("system = \"macos\""),
        "{}",
        result.stderr
    );
    let result = world.run_with(&["--needs", "beos"], &["true"]);
    assert_eq!(result.code, 125);
    assert!(result.stderr.contains("neither"), "{}", result.stderr);
}
