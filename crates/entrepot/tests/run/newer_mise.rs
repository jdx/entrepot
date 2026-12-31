//! Projects that need a newer mise than the worker's, with a stand-in for it.

use crate::world::{World, eventually, finish, read_until, servers, signal};
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::LazyLock;
use std::time::SystemTime;

/// What the stand-in does, called with its own path. A copy that updated itself
/// has its version in a file beside it. In the worker's home, `released` has all
/// versions that can be fetched, `offline` a part of the path of those that can't
/// fetch, and while there is `slow`, fetching doesn't end.
const SCRIPT: &str = r#"
self=$1; shift
here=$(dirname "$self")
version=$(cat "$here/version" 2>/dev/null || cat "$HOME/version")
echo "$version $*" >>"$HOME/calls"
older() { [ "$1" != "$2" ] && [ "$(printf '%s\n%s\n' "$1" "$2" | sort -V | head -1)" = "$1" ]; }
case $1 in
--version) echo "$version linux-x64 (2026-01-01)"; exit ;;
self-update)
  case $self in *"$(cat "$HOME/offline" 2>/dev/null || echo nowhere)"*) echo "mise: no network" >&2; exit 1 ;; esac
  echo half >"$here/partial"
  echo "$https_proxy ${OTHER-unset}" >"$HOME/network"
  while [ -e "$HOME/slow" ]; do echo >"$HOME/fetching"; sleep 0.05; done
  wanted=${4:-$(tail -1 "$HOME/released")}
  grep -qx "$wanted" "$HOME/released" || { echo "mise: $wanted not found" >&2; exit 1; }
  rm "$here/partial"
  echo "$wanted" >"$here/version"
  exit ;;
esac
minimum=$(sed -n 's/^min_version = "\(.*\)"/\1/p; s/^min_version = { hard = "\([^"]*\)".*/\1/p' mise.toml)
if [ -n "$minimum" ] && older "$version" "$minimum"; then
  echo "mise version $minimum is required, but you are using $version" >&2
  exit 1
fi
[ "$1" = exec ] || exit 0
shift 2
exec "$@"
"#;

/// A program, since a script isn't taken for mise itself. All it does is start
/// the script.
static PROGRAM: LazyLock<(tempfile::TempDir, PathBuf)> = LazyLock::new(|| {
    let dir = tempfile::tempdir().unwrap();
    let source = r#"
        use std::os::unix::process::CommandExt;
        fn main() {
            let script = std::path::Path::new(&std::env::var_os("HOME").unwrap()).join("mise.sh");
            let mut sh = std::process::Command::new("/bin/sh");
            sh.arg(script).arg(std::env::current_exe().unwrap());
            panic!("{}", sh.args(std::env::args_os().skip(1)).exec());
        }
    "#;
    fs::write(dir.path().join("mise.rs"), source).unwrap();
    // Beside cargo, since a proxy for it would need the real home.
    let rustc = Path::new(&std::env::var_os("CARGO").unwrap()).with_file_name("rustc");
    let program = dir.path().join("mise");
    let mut command = Command::new(rustc);
    command
        .arg("-o")
        .arg(&program)
        .arg(dir.path().join("mise.rs"));
    let out = command.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (dir, program)
});

const OLD: &str = "2026.12.9";
const NEW: &str = "2026.12.10";

/// The worker has version `own`, and the project says `min_version = <minimum>`.
fn world(own: &str, minimum: &str) -> World {
    let world = World::new();
    world.write("worker/mise.sh", SCRIPT);
    world.write("worker/version", own);
    world.write("worker/released", &format!("{OLD}\n{NEW}\n2026.12.12\n"));
    fs::create_dir_all(own_mise(&world).parent().unwrap()).unwrap();
    fs::copy(&PROGRAM.1, own_mise(&world)).unwrap();
    require(&world, minimum);
    world
}

fn require(world: &World, minimum: &str) {
    world.write("repo/mise.toml", &format!("min_version = {minimum}\n"));
}

fn own_mise(world: &World) -> PathBuf {
    world.dir.path().join("worker/.local/bin/mise")
}

fn quoted(version: &str) -> String {
    format!("\"{version}\"")
}

/// Calls of mise whose arguments begin with `what`, by the version that ran.
fn callers(world: &World, what: &str) -> Vec<String> {
    let calls = fs::read_to_string(world.dir.path().join("worker/calls")).unwrap_or_default();
    let calls = calls.lines().filter_map(|line| line.split_once(' '));
    calls
        .filter(|(_, args)| args.starts_with(what))
        .map(|(version, _)| version.to_owned())
        .collect()
}

fn remove(world: &World, name: &str) {
    fs::remove_file(world.dir.path().join("worker").join(name)).unwrap();
}

/// What is where entrepot keeps versions of mise.
fn kept(root: &Path) -> Vec<String> {
    let entries = fs::read_dir(root.join("mise")).into_iter().flatten();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn one_that_is_new_enough_is_used() {
    for minimum in [OLD, "2026.1.10"] {
        let world = world(OLD, &quoted(minimum));
        let result = world.sh("mise --version; echo ${MISE_DATA_DIR-none}");
        assert!(result.stdout.starts_with(OLD), "{}", result.stdout);
        assert!(result.stdout.ends_with("none\n"), "{}", result.stdout);
        assert!(!result.stderr.contains("fetching"), "{}", result.stderr);
        assert!(callers(&world, "config").is_empty());
        assert!(kept(&world.root()).is_empty());
    }
}

#[test]
fn a_newer_one_is_fetched_once_and_does_everything() {
    let world = world(OLD, &quoted(NEW));
    let before = (
        fs::read(own_mise(&world)).unwrap(),
        fs::metadata(own_mise(&world)).unwrap().modified().unwrap(),
    );
    for run in 0..2 {
        let result =
            world.sh("mise --version; echo $MISE_DATA_DIR; echo $MISE_INSTALLS_DIR; exit 3");
        assert_eq!(result.code, 3, "{}", result.stderr);
        let lines: Vec<_> = result.stdout.lines().collect();
        assert!(lines[0].starts_with(NEW), "{}", result.stdout);
        // So that the account's shims don't come to depend on it.
        assert!(
            lines[1].ends_with(&format!("/mise/{NEW}/data")),
            "{}",
            lines[1]
        );
        assert!(lines[2].ends_with("worker/.local/share/mise/installs"));
        let said = format!("fetching mise {NEW}");
        assert_eq!(result.stderr.contains(&said), run == 0, "{}", result.stderr);
    }
    assert_eq!(callers(&world, "self-update"), [OLD]);
    for (what, count) in [("trust", 1), ("install", 1), ("exec", 2)] {
        assert_eq!(callers(&world, what), vec![NEW; count], "{what}");
    }
    assert_eq!(kept(&world.root()), [NEW]);
    let own = own_mise(&world);
    let after = fs::metadata(&own).unwrap().modified().unwrap();
    assert!((fs::read(&own).unwrap(), after) == before);

    // Once the worker has a newer one itself, that is used again.
    world.write("worker/version", "2026.12.11");
    let result = world.sh("mise --version");
    assert!(result.stdout.starts_with("2026.12.11"), "{}", result.stdout);
}

#[test]
fn one_that_was_deleted_and_fetched_again_gets_its_wrappers_back() {
    let world = world(OLD, &quoted(NEW));
    for count in 1..=2 {
        assert_eq!(world.sh("true").code, 0);
        eventually("it settles", || servers(&world).is_empty());
        // Installing makes them.
        assert_eq!(callers(&world, "install").len(), count);
        fs::remove_dir_all(world.root().join("mise")).unwrap();
    }
}

#[test]
fn fetching_gets_the_proxy_of_the_run_and_nothing_else() {
    let world = world(OLD, &quoted(NEW));
    let flags = ["--env", "https_proxy=http://oak:1", "--env", "OTHER=1"];
    let result = world.run_with(&flags, &["true"]);
    assert_eq!(result.code, 0, "{}", result.stderr);
    let network = fs::read_to_string(world.dir.path().join("worker/network")).unwrap();
    assert_eq!(network, "http://oak:1 unset\n");
}

#[test]
fn only_what_mise_insists_on_counts() {
    let world = world(OLD, &format!("{{ hard = \"{OLD}\", soft = \"{NEW}\" }}"));
    let result = world.sh("mise --version");
    assert!(result.stdout.starts_with(OLD), "{}", result.stdout);
    // This is for another environment, which only mise can tell.
    world.write("repo/mise.other.toml", &format!("min_version = '{NEW}'\n"));
    let result = world.sh("mise --version");
    assert!(result.stdout.starts_with(OLD), "{}", result.stdout);
    assert!(callers(&world, "self-update").is_empty());
    require(
        &world,
        &format!("{{ hard = \"{NEW}\", soft = \"2027.1.1\" }}"),
    );
    let result = world.sh("mise --version");
    assert!(result.stdout.starts_with(NEW), "{}", result.stdout);
}

#[test]
fn a_number_that_was_never_released_gives_a_newer_one() {
    let world = world(OLD, "\"2026.12.11\"");
    let result = world.sh("mise --version");
    assert!(result.stdout.starts_with("2026.12.12"), "{}", result.stderr);
    // It will also do for a project that needs less.
    require(&world, &quoted(NEW));
    let result = world.sh("mise --version");
    assert!(result.stdout.starts_with("2026.12.12"), "{}", result.stderr);
    assert_eq!(kept(&world.root()), ["2026.12.12"]);
}

#[test]
fn without_one_the_command_does_not_start() {
    let world = world(OLD, &quoted(NEW));
    world.write("worker/offline", "/");
    for (flags, code) in [(&[][..], 125), (&["--not-started", "75"][..], 75)] {
        let result = world.run_with(flags, &["touch", "started"]);
        assert_eq!(result.code, code, "{}", result.stderr);
        for expected in ["`oak`", OLD, NEW, "no network", "update mise on the worker"] {
            assert!(result.stderr.contains(expected), "{}", result.stderr);
        }
    }
    assert!(world.in_copies("started").is_empty());
    assert!(kept(&world.root()).is_empty());
    remove(&world, "offline");
    // Neither does a version that is still too old.
    world.write("worker/released", OLD);
    assert_eq!(world.sh("true").code, 125);
    assert!(kept(&world.root()).is_empty());
    world.write("worker/released", NEW);
    assert_eq!(world.sh("true").code, 0);
}

#[test]
fn a_script_in_the_place_of_mise_is_not_told_to_update() {
    let world = world(OLD, &quoted(NEW));
    // It would update the worker's own mise.
    fs::rename(own_mise(&world), world.dir.path().join("worker/real")).unwrap();
    crate::lifetime::script(&world, "wrapper", "#!/bin/sh\nexec \"$HOME/real\" \"$@\"\n");
    fs::rename(world.dir.path().join("wrapper"), own_mise(&world)).unwrap();
    let result = world.sh("true");
    assert_eq!(result.code, 125);
    assert!(result.stderr.contains("is a script"), "{}", result.stderr);
    assert!(callers(&world, "self-update").is_empty());
}

#[test]
fn runs_that_start_together_fetch_it_once() {
    let world = world(OLD, &quoted(NEW));
    world.commit();
    let other = world.dir.path().join("other");
    world.git(&["worktree", "add", "-q", other.to_str().unwrap()]);
    world.write("worker/slow", "");
    let start = |dir: &Path| {
        let mut command = world.entrepot(&["run", "--", "mise", "--version"]);
        command.current_dir(dir).spawn().unwrap()
    };
    let mut first = start(&world.repo());
    let (_, _err) = read_until(&mut first, "fetching mise");
    let mut second = start(&other);
    let (_, mut err) = read_until(&mut second, "waiting for another run to fetch mise");
    remove(&world, "slow");
    for child in [first, second] {
        let result = finish(child);
        assert_eq!(result.code, 0);
        assert!(result.stdout.starts_with(NEW), "{}", result.stdout);
    }
    let mut stderr = String::new();
    err.read_to_string(&mut stderr).unwrap();
    assert!(!stderr.contains("fetching"), "{stderr}");
    assert_eq!(callers(&world, "self-update").len(), 1);
    assert_eq!(kept(&world.root()), [NEW]);
}

#[test]
fn nothing_half_fetched_is_ever_used() {
    // The worker's process is killed, or the run is interrupted.
    for killed in [true, false] {
        let world = world(OLD, &quoted(NEW));
        world.write("worker/slow", "");
        let mut entrepot = world.entrepot(&["run", "--", "touch", "started"]);
        let child = entrepot.spawn().unwrap();
        let fetching = world.dir.path().join("worker/fetching");
        eventually("it is fetching", || fetching.exists());
        if killed {
            for server in servers(&world) {
                signal(server as u32, libc::SIGKILL);
            }
        } else {
            signal(child.id(), libc::SIGINT);
        }
        let result = finish(child);
        let code = if killed { 125 } else { 130 };
        assert_eq!(result.code, code, "{}", result.stderr);
        assert_eq!(kept(&world.root()).len(), usize::from(killed));
        remove(&world, "slow");
        let result = world.sh("mise --version");
        assert!(result.stdout.starts_with(NEW), "{}", result.stderr);
        assert_eq!(kept(&world.root()), [NEW]);
        assert!(world.in_copies("started").is_empty());
    }
}

#[test]
fn another_worker_takes_over_from_one_that_cannot_fetch_it() {
    let world = world(OLD, &quoted(NEW));
    world.write(
        "home/.config/entrepot/config.toml",
        "worker = 'oak'\n\
         [workers.elm]\nsystem = 'macos'\nroot = '~/elm'\n\
         [workers.ash]\nsystem = 'macos'\nroot = '~/ash'\n",
    );
    let run = || world.run_with(&["--needs", "macos"], &["pwd"]);
    // Whichever it takes first.
    world.write("worker/offline", "/");
    let result = run();
    assert_eq!(result.code, 125, "{}", result.stderr);
    assert_eq!(result.stderr.matches("trying another worker").count(), 1);
    for worker in ["`elm`", "`ash`"] {
        assert!(result.stderr.contains(worker), "{}", result.stderr);
    }
    for (offline, used) in [("elm", "ash"), ("ash", "elm")] {
        world.write("worker/offline", &format!("/{offline}/"));
        let _ = fs::remove_dir_all(world.dir.path().join("worker").join(offline).join("mise"));
        let result = run();
        assert_eq!(result.code, 0, "{}", result.stderr);
        assert!(
            result.stdout.contains(&format!("/{used}/")),
            "{}",
            result.stdout
        );
    }
}

#[test]
fn one_that_no_run_uses_is_deleted() {
    let world = world(OLD, &quoted(NEW));
    assert_eq!(world.sh("true").code, 0);
    eventually("it settles", || servers(&world).is_empty());
    let mise = world.root().join("mise").join(NEW).join("bin/mise");
    let long_ago = SystemTime::now() - std::time::Duration::from_secs(4 * 24 * 3600);
    let set = |time| fs::File::open(&mise).unwrap().set_modified(time).unwrap();
    set(long_ago);
    // Another use keeps it.
    assert_eq!(world.sh("true").code, 0);
    eventually("it settles", || servers(&world).is_empty());
    assert_eq!(kept(&world.root()), [NEW]);
    set(long_ago);
    require(&world, &quoted(OLD));
    assert_eq!(world.sh("true").code, 0);
    eventually("it settles", || servers(&world).is_empty());
    assert!(kept(&world.root()).is_empty());
}
