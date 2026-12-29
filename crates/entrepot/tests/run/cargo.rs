//! A real build: the point of keeping copies, and the easiest place to get a
//! false pass.

use crate::world::World;

fn project() -> World {
    let world = World::new();
    world.write(
        "repo/Cargo.toml",
        "[package]\nname = 'demo'\nversion = '0.0.0'\nedition = '2024'\n",
    );
    world.write(
        "repo/src/lib.rs",
        "pub fn two() -> i32 { 2 }\n#[test]\nfn is_two() { assert_eq!(two(), 2); }\n",
    );
    world.git(&["add", "-A"]);
    world
}

const TEST: &[&str] = &["cargo", "test", "--offline", "--lib"];

#[test]
fn unchanged_code_is_not_compiled_again() {
    let world = project();
    let first = world.run(TEST);
    assert_eq!(first.code, 0, "{}", first.stderr);
    assert!(first.stderr.contains("Compiling demo"), "{}", first.stderr);
    let again = world.run(TEST);
    assert_eq!(again.code, 0);
    assert!(!again.stderr.contains("Compiling"), "{}", again.stderr);
    world.commit();
    assert!(!world.run(TEST).stderr.contains("Compiling"));
}

#[test]
fn a_change_is_always_compiled() {
    let world = project();
    assert_eq!(world.run(TEST).code, 0);
    let good = std::fs::read_to_string(world.repo().join("src/lib.rs")).unwrap();
    for _ in 0..3 {
        // The same length, so that only the content differs.
        world.write("repo/src/lib.rs", &good.replace("{ 2 }", "{ 3 }"));
        let broken = world.run(TEST);
        assert_eq!(broken.code, 101);
        assert!(broken.stdout.contains("1 failed"), "{}", broken.stdout);
        world.write("repo/src/lib.rs", &good);
        assert_eq!(world.run(TEST).code, 0);
    }
}

#[test]
fn an_edit_made_during_a_build_is_compiled_by_the_next() {
    let world = project();
    let good = std::fs::read_to_string(world.repo().join("src/lib.rs")).unwrap();
    let script = format!("echo ready; {}; cargo test --offline --lib", world.gate());
    let first = world.start_ready(&script);
    // After the first snapshot, before its build even begins.
    world.write("repo/src/lib.rs", &good.replace("{ 2 }", "{ 3 }"));
    world.open_gate();
    assert_eq!(crate::world::finish(first).code, 0);
    assert_eq!(world.run(TEST).code, 101);
}

#[test]
fn another_worktree_gets_its_own_code() {
    let world = project();
    world.commit();
    world.git(&["worktree", "add", "-q", "-b", "other", "../other"]);
    assert_eq!(world.run(TEST).code, 0);
    let good = std::fs::read_to_string(world.repo().join("src/lib.rs")).unwrap();
    world.write("other/src/lib.rs", &good.replace("{ 2 }", "{ 3 }"));
    let other = |world: &World| {
        let mut command = world.entrepot(&["run", "--", "cargo", "test", "--offline", "--lib"]);
        command.current_dir(world.dir.path().join("other"));
        command.output().unwrap()
    };
    assert_eq!(other(&world).status.code(), Some(101));
    assert_eq!(world.copies(), 2);
    assert_eq!(world.run(TEST).code, 0);
}

#[test]
fn a_deleted_worktree_leaves_its_build_to_the_next() {
    let world = project();
    world.commit();
    let run = |name: &str| {
        let dir = format!("../{name}");
        world.git(&["worktree", "add", "-q", "-b", name, &dir]);
        let mut command = world.entrepot(&["run", "--", "cargo", "test", "--offline", "--lib"]);
        command.current_dir(world.dir.path().join(name));
        let out = command.output().unwrap();
        world.git(&["worktree", "remove", "--force", &dir]);
        assert_eq!(out.status.code(), Some(0));
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    assert!(run("first").contains("Compiling"));
    assert!(!run("second").contains("Compiling"));
    assert_eq!(world.copies(), 1);
}
