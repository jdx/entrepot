//! Every test changes a real repository, brings a copy up to date and compares
//! the two completely.

#![cfg(unix)]

use entrepot_core::{Entry, Kind, Manifest, RelPath};
use entrepot_snapshot::apply::{self, Source};
use entrepot_snapshot::{Applied, BadName, CopyDir, Objects, Options, Snapshot, remove_all, take};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{FileExt as _, MetadataExt as _, PermissionsExt as _, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

struct World {
    dir: TempDir,
    include: Vec<PathBuf>,
    name: String,
}

/// Git without what a Git hook that runs these tests has set. It would point
/// them at the repository that is being committed to.
fn git_in(dir: &Path) -> Command {
    let mut git = Command::new("git");
    git.current_dir(dir);
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            git.env_remove(name);
        }
    }
    git
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_in(dir)
        .args(["-c", "protocol.file.allow=always"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .envs([
            ("GIT_AUTHOR_NAME", "a"),
            ("GIT_AUTHOR_EMAIL", "a@example.com"),
        ])
        .envs([
            ("GIT_COMMITTER_NAME", "a"),
            ("GIT_COMMITTER_EMAIL", "a@example.com"),
        ])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        return format!("exit {:?}\n{text}", out.status.code());
    }
    text
}

impl World {
    /// A repository with one commit: `a`, `src/lib.rs` and a rule that ignores
    /// `target` and `.env`.
    fn new() -> Self {
        let world = Self {
            dir: tempfile::tempdir().unwrap(),
            include: vec![],
            name: "repo".into(),
        };
        fs::create_dir(world.repo()).unwrap();
        git(&world.repo(), &["init", "-q", "-b", "main"]);
        world.write(".gitignore", "/target\n.env\n*.log\n");
        world.write("a", "one\n");
        world.write("src/lib.rs", "fn lib() {}\n");
        world.commit("first");
        world
    }

    fn repo(&self) -> PathBuf {
        self.dir.path().join("repo")
    }

    fn copy(&self) -> CopyDir {
        CopyDir {
            dir: self.dir.path().join("worker/1"),
            name: self.name.clone(),
        }
    }

    fn write(&self, path: &str, content: &str) {
        write(&self.repo().join(path), content);
    }

    fn commit(&self, message: &str) {
        git(&self.repo(), &["add", "-A"]);
        git(&self.repo(), &["commit", "-qm", message]);
    }

    fn take(&self) -> Snapshot {
        let options = Options {
            include: self.include.clone(),
            cache: Some(self.dir.path().join("cache")),
        };
        take(&self.repo(), &options).unwrap()
    }

    /// Do what the client and the worker do, without the connection.
    fn send(&self, snapshot: &Snapshot) -> (PathBuf, PathBuf) {
        let blobs = self.dir.path().join("worker/blobs");
        let objects = self.dir.path().join("worker/git");
        fs::create_dir_all(&blobs).unwrap();
        for entry in snapshot.manifest.entries() {
            if let Kind::File { hash, .. } = &entry.kind {
                let from = self.repo().join(entry.path.as_path());
                let to = blobs.join(hash.hex());
                if !to.exists() {
                    fs::copy(from, &to).unwrap();
                }
            }
        }
        let store = Objects::open(&objects, &snapshot.git).unwrap();
        let missing = store.missing(&snapshot.git.tips);
        if !missing.is_empty() {
            let mut pack = snapshot.repo.pack(&missing, &store.have()).unwrap();
            store
                .receive(pack.stdout.as_mut().unwrap(), &missing)
                .unwrap();
            assert!(pack.wait().unwrap().success());
            assert!(store.missing(&snapshot.git.tips).is_empty());
        }
        (blobs, objects)
    }

    fn apply(&self, snapshot: &Snapshot) -> Applied {
        let (blobs, objects) = self.send(snapshot);
        let source = Source {
            blobs: &blobs,
            objects: &objects,
        };
        fs::create_dir_all(&self.copy().dir).unwrap();
        apply::apply(
            &self.copy(),
            &snapshot.manifest,
            &snapshot.git,
            source,
            &|| Ok(()),
        )
        .unwrap()
    }

    /// Bring the copy up to date and check that it equals the worktree.
    fn sync(&self) -> Applied {
        let applied = self.apply(&self.take());
        self.assert_same();
        applied
    }

    fn assert_same(&self) {
        let (repo, copy) = (self.repo(), self.copy().tree());
        assert_eq!(files(&repo), files(&copy));
        for args in [
            &["status", "--porcelain"][..],
            &["rev-parse", "HEAD"],
            &["symbolic-ref", "-q", "HEAD"],
            &["describe", "--tags", "--always", "--dirty"],
            &["ls-files", "--stage"],
            &["log", "--format=%H %s"],
            &["tag", "--merged"],
            &["diff"],
            &["diff", "--cached"],
        ] {
            assert_eq!(git(&repo, args), git(&copy, args), "git {args:?}");
        }
        assert!(git(&copy, &["fsck", "--connectivity-only", "--no-dangling"]).is_empty());
    }

    fn mtime(&self, path: &str) -> (i64, i64) {
        let meta = fs::symlink_metadata(self.copy().tree().join(path)).unwrap();
        (meta.mtime(), meta.mtime_nsec())
    }

    fn read_copy(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.copy().tree().join(path)).ok()
    }
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// Everything but `.git` and ignored files: path, mode and content.
fn files(root: &Path) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, (u32, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(root).unwrap().to_owned();
            let name = rel.file_name().unwrap().to_string_lossy();
            let ignored = [".git", ".env"].contains(&&*name)
                || name.ends_with(".log")
                || rel == Path::new("target");
            if ignored {
                continue;
            }
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                walk(root, &path, out);
            } else if meta.is_symlink() {
                let target = fs::read_link(&path).unwrap();
                out.insert(rel, (0, target.into_os_string().into_encoded_bytes()));
            } else {
                out.insert(rel, (meta.mode(), fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

const NOTHING: Applied = Applied {
    written: 0,
    deleted: 0,
};

#[test]
fn uncommitted_changes_are_included() {
    let world = World::new();
    world.sync();
    world.write("a", "changed\n");
    world.write("new/untracked", "x");
    world.write("staged", "x");
    git(&world.repo(), &["add", "staged"]);
    world.write("staged", "staged, then changed again");
    fs::remove_file(world.repo().join("src/lib.rs")).unwrap();
    let applied = world.sync();
    assert_eq!((applied.written, applied.deleted), (3, 1));
    assert!(!world.copy().tree().join("src").exists());
}

#[test]
fn nothing_is_written_when_nothing_changed() {
    let world = World::new();
    world.write("a", "changed\n");
    world.sync();
    let before = world.mtime("a");
    assert_eq!(world.sync(), NOTHING);
    // Committing moves HEAD and the index but no file.
    world.commit("second");
    assert_eq!(world.sync(), NOTHING);
    assert_eq!(world.mtime("a"), before);
}

#[test]
fn a_changed_file_is_newer_than_everything_built_before() {
    let world = World::new();
    world.sync();
    // A build that ended after the edit was made, but didn't see it.
    world.write("a", "edited\n");
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    let file = fs::File::options().write(true).open(world.repo().join("a"));
    file.unwrap().set_modified(old).unwrap();
    let output = world.copy().tree().join("target/output");
    write(&output, "built");
    let built = fs::metadata(&output).unwrap();
    world.sync();
    assert!(world.mtime("a") > (built.mtime(), built.mtime_nsec()));
}

#[test]
fn a_changed_file_is_newer_even_when_the_clock_went_back() {
    let world = World::new();
    world.sync();
    let state = world.copy().dir.join("state");
    // Pretend that the last command finished an hour from now. That time is the
    // last field: a zigzag varint, 9 bytes long for any time in this century.
    let mut bytes = fs::read(&state).unwrap();
    let at = bytes.len() - 9;
    let mut time = bytes[at..]
        .iter()
        .enumerate()
        .fold(0u64, |n, (i, b)| n | u64::from(b & 0x7f) << (7 * i));
    time += 2 * 3_600_000_000_000;
    for byte in &mut bytes[at..] {
        *byte = (time & 0x7f) as u8 | 0x80;
        time >>= 7;
    }
    *bytes.last_mut().unwrap() &= 0x7f;
    fs::write(&state, bytes).unwrap();
    world.write("a", "edited\n");
    world.sync();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    assert!(world.mtime("a").0 > now.as_secs() as i64 + 3000);
}

#[test]
fn files_that_a_command_changed_are_put_back() {
    let world = World::new();
    world.sync();
    let tree = world.copy().tree();
    let old = fs::metadata(tree.join("a")).unwrap().modified().unwrap();
    // Same size and same modification time.
    fs::write(tree.join("a"), "ONE\n").unwrap();
    let file = fs::File::options().write(true).open(tree.join("a"));
    file.unwrap().set_modified(old).unwrap();
    fs::remove_file(tree.join("src/lib.rs")).unwrap();
    write(&tree.join("src/lib.rs/now/a/directory"), "x");
    write(&tree.join("left/over"), "x");
    fs::set_permissions(tree.join(".gitignore"), fs::Permissions::from_mode(0o600)).unwrap();
    git(&tree, &["commit", "-qam", "a commit made by a test"]);
    git(&tree, &["tag", "made-by-a-test"]);
    world.sync();
    assert!(!tree.join("left").exists());
    assert!(!git(&tree, &["tag"]).contains("made-by-a-test"));
}

#[test]
fn a_directory_replaced_by_a_link_is_not_written_through() {
    let world = World::new();
    world.sync();
    let outside = world.dir.path().join("outside");
    write(&outside.join("lib.rs"), "precious");
    let src = world.copy().tree().join("src");
    fs::remove_dir_all(&src).unwrap();
    symlink(&outside, &src).unwrap();
    world.write("src/lib.rs", "changed\n");
    world.sync();
    symlink(&outside, world.copy().tree().join("src2")).unwrap();
    fs::remove_dir_all(&src).unwrap();
    symlink(&outside, &src).unwrap();
    fs::remove_file(world.repo().join("src/lib.rs")).unwrap();
    world.sync();
    assert_eq!(
        fs::read_to_string(outside.join("lib.rs")).unwrap(),
        "precious"
    );
}

#[test]
fn repositories_that_a_command_made_are_removed() {
    let world = World::new();
    world.sync();
    let tree = world.copy().tree();
    git(&tree, &["init", "-q", "scratch"]);
    write(&tree.join("scratch/file"), "x");
    git(&tree, &["init", "-q", "src"]);
    write(&tree.join("src/extra.rs"), "x");
    world.sync();
    assert!(!tree.join("scratch").exists());
    assert!(!tree.join("src/.git").exists());
}

#[test]
fn ignored_files_are_named_and_not_sent() {
    let mut world = World::new();
    world.write(".env", "SECRET=1");
    world.write("target/debug/x", "local build");
    world.write("deep/.env", "SECRET=2");
    world.write("deep/kept", "x");
    git(&world.repo(), &["init", "-q", "other-repo"]);
    world.write("other-repo/file", "x");
    symlink("/somewhere/else", world.repo().join("elsewhere")).unwrap();
    let snapshot = world.take();
    assert_eq!(
        snapshot.left_out,
        [".env", "deep/.env", "elsewhere", "other-repo/", "target/"]
    );
    world.apply(&snapshot);
    assert_eq!(world.read_copy(".env"), None);
    assert_eq!(world.read_copy("deep/.env"), None);
    assert_eq!(world.read_copy("deep/kept").as_deref(), Some("x"));
    assert!(!world.copy().tree().join("other-repo").exists());

    world.include = vec!["target/debug".into()];
    let snapshot = world.take();
    assert!(!snapshot.left_out.contains(&"target/debug/".to_owned()));
    world.apply(&snapshot);
    assert_eq!(
        world.read_copy("target/debug/x").as_deref(),
        Some("local build")
    );
    // No longer asked for, so no longer there.
    world.include.clear();
    world.apply(&world.take());
    assert_eq!(world.read_copy("target/debug/x"), None);
}

#[test]
fn build_output_stays() {
    let world = World::new();
    world.sync();
    let output = world.copy().tree().join("target/debug/output");
    write(&output, "built");
    write(&world.copy().tree().join("run.log"), "log");
    world.write("a", "changed\n");
    world.sync();
    assert_eq!(fs::read_to_string(&output).unwrap(), "built");
    assert_eq!(world.read_copy("run.log").as_deref(), Some("log"));
    // Until the file stops being ignored.
    world.write(".gitignore", "/target\n.env\n");
    world.sync();
    assert_eq!(world.read_copy("run.log"), None);
}

#[test]
fn ignore_rules_outside_the_worktree_count_too() {
    let world = World::new();
    write(&world.repo().join(".git/info/exclude"), "private\n");
    world.write("private", "x");
    assert_eq!(world.take().left_out, ["private"]);
    world.sync_ignoring("private");
}

impl World {
    /// Like `sync`, with one file that only the worktree has.
    fn sync_ignoring(&self, name: &str) {
        self.apply(&self.take());
        assert_eq!(self.read_copy(name), None);
        assert_eq!(
            git(&self.repo(), &["status", "--porcelain"]),
            git(&self.copy().tree(), &["status", "--porcelain"])
        );
        write(&self.copy().tree().join(name), "made on the worker");
        self.apply(&self.take());
        assert_eq!(self.read_copy(name).as_deref(), Some("made on the worker"));
    }
}

#[test]
fn odd_files() {
    let world = World::new();
    world.write("with space/and\nnewline", "x");
    world.write("-dash", "x");
    world.write("üñí", "x");
    world.write("empty", "");
    world.write("script", "#!/bin/sh\n");
    let set = |name: &str, mode| {
        let mode = fs::Permissions::from_mode(mode);
        fs::set_permissions(world.repo().join(name), mode).unwrap();
    };
    set("script", 0o755);
    set("empty", 0o444);
    symlink("a", world.repo().join("link")).unwrap();
    symlink("nowhere", world.repo().join("dangling")).unwrap();
    symlink("src", world.repo().join("dirlink")).unwrap();
    world.sync();
    set("script", 0o644);
    fs::remove_file(world.repo().join("link")).unwrap();
    symlink("empty", world.repo().join("link")).unwrap();
    // A file becomes a directory, a directory a link, and a link a file.
    fs::remove_file(world.repo().join("a")).unwrap();
    world.write("a/b", "x");
    fs::remove_dir_all(world.repo().join("src")).unwrap();
    symlink("a", world.repo().join("src")).unwrap();
    fs::remove_file(world.repo().join("dirlink")).unwrap();
    world.write("dirlink", "x");
    world.sync();
    world.commit("second");
    world.sync();
}

#[test]
fn read_only_directories_left_by_a_command_are_removed() {
    let world = World::new();
    world.sync();
    let dir = world.copy().tree().join("left/over");
    write(&dir.join("file"), "x");
    git(&world.copy().tree(), &["init", "-q", "left/repo"]);
    fs::set_permissions(
        world.copy().tree().join("left/repo/.git"),
        fs::Permissions::from_mode(0o500),
    )
    .unwrap();
    world.sync();
}

#[test]
fn history_tags_and_branches() {
    let world = World::new();
    let repo = world.repo();
    git(&repo, &["tag", "v1"]);
    git(&repo, &["tag", "-m", "annotated", "v2"]);
    world.sync();
    for i in 0..3 {
        world.write("a", &format!("{i}\n"));
        world.commit("more");
    }
    git(&repo, &["tag", "v3"]);
    world.write("a", "dirty\n");
    world.sync();
    assert_eq!(
        git(&world.copy().tree(), &["describe", "--dirty", "--tags"]),
        "v3-dirty\n"
    );
    git(&repo, &["checkout", "-q", "-f", "--detach", "v1"]);
    world.sync();
    git(&repo, &["checkout", "-q", "-b", "topic/x"]);
    world.sync();
    git(&repo, &["tag", "-d", "v1"]);
    world.sync();
}

#[test]
fn amending_and_an_unborn_branch() {
    let world = World::new();
    let repo = world.repo();
    world.sync();
    world.write("a", "amended\n");
    git(&repo, &["commit", "-qa", "--amend", "-m", "amended"]);
    world.sync();
    git(&repo, &["checkout", "-q", "--orphan", "empty"]);
    world.sync();
}

#[test]
fn a_merge_conflict() {
    let world = World::new();
    let repo = world.repo();
    git(&repo, &["checkout", "-q", "-b", "other"]);
    world.write("a", "theirs\n");
    world.commit("theirs");
    git(&repo, &["checkout", "-q", "main"]);
    world.write("a", "ours\n");
    world.commit("ours");
    world.sync();
    git(&repo, &["merge", "-q", "other"]);
    assert!(git(&repo, &["status", "--porcelain"]).contains("UU a"));
    world.sync();
    world.write("a", "both\n");
    world.commit("merged");
    world.sync();
}

#[test]
fn a_linked_worktree() {
    let world = World::new();
    let repo = world.repo();
    let main = world.dir.path().join("main");
    fs::rename(&repo, &main).unwrap();
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "topic",
            repo.to_str().unwrap(),
        ],
    );
    world.write("a", "changed\n");
    world.sync();
    assert_eq!(world.take().repo.worktrees().len(), 2);
    fs::remove_dir_all(&repo).unwrap();
    assert_eq!(
        entrepot_snapshot::git::Repo::find(&main)
            .unwrap()
            .worktrees()
            .len(),
        1
    );
}

#[test]
fn a_shallow_clone_that_gets_its_history_later() {
    let world = World::new();
    let repo = world.repo();
    for i in 0..5 {
        world.write("a", &format!("{i}\n"));
        world.commit("more");
    }
    let full = world.dir.path().join("full");
    fs::rename(&repo, &full).unwrap();
    let url = format!("file://{}", full.display());
    git(
        world.dir.path(),
        &["clone", "-q", "--depth=2", &url, "repo"],
    );
    world.sync();
    assert_eq!(
        git(&world.copy().tree(), &["rev-list", "--count", "HEAD"]),
        "2\n"
    );
    git(&repo, &["fetch", "-q", "--unshallow"]);
    world.sync();
    assert_eq!(
        git(&world.copy().tree(), &["rev-list", "--count", "HEAD"]),
        "6\n"
    );
}

#[test]
fn a_sparse_checkout() {
    let world = World::new();
    world.write("docs/x", "x");
    world.commit("docs");
    git(&world.repo(), &["sparse-checkout", "set", "src"]);
    assert!(!world.repo().join("docs").exists());
    world.sync();
    git(&world.repo(), &["sparse-checkout", "disable"]);
    world.sync();
}

#[test]
fn submodules() {
    let world = World::new();
    let repo = world.repo();
    let lib = world.dir.path().join("lib");
    fs::create_dir(&lib).unwrap();
    git(&lib, &["init", "-q"]);
    write(&lib.join("lib.txt"), "lib");
    git(&lib, &["add", "-A"]);
    git(&lib, &["commit", "-qm", "lib"]);
    git(
        &repo,
        &[
            "submodule",
            "--quiet",
            "add",
            lib.to_str().unwrap(),
            "vendor/lib",
        ],
    );
    world.commit("submodule");
    world.sync();
    assert_eq!(
        world.read_copy("vendor/lib/lib.txt").as_deref(),
        Some("lib")
    );
    // Changes inside it are sent as well. Git reports them only where the
    // submodule's own repository is, so compare just the files.
    world.write("vendor/lib/new.txt", "new");
    world.write("vendor/lib/lib.txt", "changed");
    write(&world.copy().tree().join("vendor/lib/left-over"), "x");
    world.apply(&world.take());
    assert_eq!(files(&repo), files(&world.copy().tree()));
    git(
        &repo,
        &["submodule", "--quiet", "deinit", "-f", "vendor/lib"],
    );
    world.sync();
    assert!(world.copy().tree().join("vendor/lib").is_dir());
    // Deleting what a command left there doesn't take the directory with it.
    write(&world.copy().tree().join("vendor/lib/left-over"), "x");
    world.sync();
    assert_eq!(world.read_copy("vendor/lib/left-over"), None);
    assert!(world.copy().tree().join("vendor/lib").is_dir());
}

#[test]
fn crlf_conversion_does_not_change_what_is_sent() {
    let world = World::new();
    git(&world.repo(), &["config", "core.autocrlf", "true"]);
    world.write("dos", "one\r\ntwo\r\n");
    world.commit("dos");
    world.sync();
    assert_eq!(world.read_copy("dos").as_deref(), Some("one\r\ntwo\r\n"));
}

#[test]
fn sha256_repositories() {
    let world = World::new();
    fs::remove_dir_all(world.repo().join(".git")).unwrap();
    git(
        &world.repo(),
        &["init", "-q", "-b", "main", "--object-format=sha256"],
    );
    world.commit("first");
    world.sync();
    fs::remove_file(world.repo().join("a")).unwrap();
    world.commit("second");
    world.sync();
}

#[test]
fn a_damaged_blob_is_noticed_and_sent_again() {
    let world = World::new();
    let snapshot = world.take();
    let (blobs, objects) = world.send(&snapshot);
    let source = Source {
        blobs: &blobs,
        objects: &objects,
    };
    let Kind::File { hash, .. } = &snapshot.manifest.get(b"a").unwrap().kind else {
        panic!("not a file");
    };
    fs::write(blobs.join(hash.hex()), "two\n").unwrap();
    fs::create_dir_all(&world.copy().dir).unwrap();
    let apply = || {
        apply::apply(
            &world.copy(),
            &snapshot.manifest,
            &snapshot.git,
            source,
            &|| Ok(()),
        )
    };
    let error = format!("{:#}", apply().unwrap_err());
    assert!(error.contains("damaged"), "{error}");
    assert!(!blobs.join(hash.hex()).exists());
    world.sync();
}

#[test]
fn an_interrupted_update_is_finished_by_the_next() {
    let world = World::new();
    for i in 0..20 {
        world.write(&format!("many/{i}"), &format!("{i}"));
    }
    world.sync();
    for i in 0..20 {
        world.write(&format!("many/{i}"), &format!("{i} changed"));
    }
    let snapshot = world.take();
    let (blobs, objects) = world.send(&snapshot);
    let source = Source {
        blobs: &blobs,
        objects: &objects,
    };
    for stop_after in [3, 10, 19] {
        let left = std::cell::Cell::new(stop_after);
        let result = apply::apply(
            &world.copy(),
            &snapshot.manifest,
            &snapshot.git,
            source,
            &|| {
                left.set(left.get() - 1);
                jdx_err::ensure!(left.get() > 0, "stop");
                Ok(())
            },
        );
        assert!(result.is_err());
    }
    world.sync();
}

#[test]
fn lost_or_damaged_records_cost_no_rebuild() {
    let world = World::new();
    world.sync();
    let before = world.mtime("a");
    fs::write(world.copy().dir.join("state"), "garbage").unwrap();
    fs::write(world.copy().tree().join(".git/index"), "garbage").unwrap();
    assert_eq!(world.sync(), NOTHING);
    assert_eq!(world.mtime("a"), before);
}

#[test]
fn handing_a_copy_to_another_worktree_keeps_only_caches() {
    let world = World::new();
    world.sync();
    let tree = world.copy().tree();
    let tag = "Signature: 8a477f597d28d172789f06886806bc55\n";
    write(&tree.join("target/CACHEDIR.TAG"), tag);
    write(&tree.join("target/output"), "built");
    write(&tree.join(".env"), "generated");
    write(&tree.join("src/run.log"), "log");
    apply::hand_over(&world.copy()).unwrap();
    assert_eq!(world.read_copy("target/output").as_deref(), Some("built"));
    assert_eq!(world.read_copy(".env"), None);
    assert_eq!(world.read_copy("src/run.log"), None);
    assert_eq!(world.sync(), NOTHING);
}

#[test]
fn a_worktree_that_keeps_changing_is_reported() {
    let world = World::new();
    let stop = std::sync::atomic::AtomicBool::new(false);
    // Kept open, because closing a rewritten file can wait for the disk, and
    // meanwhile nothing would change.
    let busy = fs::File::create(world.repo().join("busy")).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut n = 0u64;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                n += 1;
                busy.write_all_at(&n.to_le_bytes(), 0).unwrap();
            }
        });
        let result = take(&world.repo(), &Options::default());
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let error = result.unwrap_err();
        assert!(error.is::<entrepot_snapshot::Unstable>(), "{error}");
        assert!(error.to_string().contains("busy"), "{error}");
    });
}

#[test]
fn a_hook_with_its_own_index() {
    // `git commit <path>` runs hooks with GIT_INDEX_FILE set. Only that process
    // may see it, so this runs the test binary again with it.
    const REPO: &str = "ENTREPOT_TEST_REPO";
    if let Some(repo) = std::env::var_os(REPO) {
        let snapshot = take(Path::new(&repo), &Options::default()).unwrap();
        assert!(!String::from_utf8_lossy(&snapshot.git.index).contains("\ta\0"));
        return;
    }
    let world = World::new();
    git(&world.repo(), &["rm", "-q", "--cached", "a"]);
    fs::rename(
        world.repo().join(".git/index"),
        world.repo().join(".git/other-index"),
    )
    .unwrap();
    git(&world.repo(), &["read-tree", "HEAD"]);
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_hook_with_its_own_index"])
        .env("GIT_INDEX_FILE", ".git/other-index")
        .env(REPO, world.repo())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}

#[test]
fn files_that_git_only_knows_about() {
    // `git add -N`: listed in the index, but not staged.
    let world = World::new();
    world.write("both", "x");
    world.write("empty", "");
    world.commit("more");
    world.sync();
    let repo = world.repo();
    world.write("dir/new", "new");
    world.write("program", "new");
    world.write("gone", "new");
    fs::set_permissions(repo.join("program"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(repo.join("gone"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("a", repo.join("link")).unwrap();
    git(&repo, &["rm", "-q", "--cached", "both"]);
    git(
        &repo,
        &[
            "add", "-N", "dir/new", "program", "gone", "link", "both", "a",
        ],
    );
    world.write("staged-empty", "");
    git(&repo, &["add", "staged-empty"]);
    fs::remove_file(repo.join("gone")).unwrap();
    assert!(git(&repo, &["status", "--porcelain"]).contains(" A program"));
    world.sync();
    assert_eq!(world.sync(), NOTHING);

    // Staging them for real, or the other way around, is noticed too.
    git(&repo, &["add", "program"]);
    git(
        &world.copy().tree(),
        &["rm", "-q", "--cached", "staged-empty"],
    );
    git(&world.copy().tree(), &["add", "-N", "staged-empty"]);
    world.sync();
}

#[test]
fn files_assumed_to_be_unchanged() {
    let world = World::new();
    world.sync();
    let flags = |dir: &Path| git(dir, &["ls-files", "-v"]);

    // Left by a command: it would hide what differs.
    git(
        &world.copy().tree(),
        &["update-index", "--assume-unchanged", "src/lib.rs"],
    );
    world.write("src/lib.rs", "changed");
    world.sync();
    assert_eq!(flags(&world.repo()), flags(&world.copy().tree()));

    // Set in the worktree: the file is sent as it is, and Git stays quiet.
    git(
        &world.repo(),
        &["update-index", "--assume-unchanged", "src/lib.rs"],
    );
    world.sync();
    assert!(flags(&world.copy().tree()).contains("h src/lib.rs"));
    assert_eq!(world.read_copy("src/lib.rs").as_deref(), Some("changed"));

    git(
        &world.repo(),
        &["update-index", "--no-assume-unchanged", "src/lib.rs"],
    );
    world.sync();
    assert_eq!(flags(&world.repo()), flags(&world.copy().tree()));
}

#[test]
fn settings_of_the_other_account_do_not_count() {
    let world = World::new();
    world.write("new.txt", "x\n");
    world.write("a", "changed\n");
    world.sync();
    let home = world.dir.path().join("home");
    write(&home.join(".config/git/ignore"), "new.txt\n");
    write(&home.join(".config/git/attributes"), "a -diff\n");
    write(&home.join(".gitconfig"), "[core]\n\tfilemode = false\n");
    fs::set_permissions(
        world.copy().tree().join("src/lib.rs"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let as_there = |args: &[&str]| {
        let out = git_in(&world.copy().tree())
            .args(args)
            .env("HOME", &home)
            .env_remove("XDG_CONFIG_HOME")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(
        as_there(&["status", "--porcelain"]),
        " M a\n M src/lib.rs\n?? new.txt\n"
    );
    assert!(as_there(&["diff", "a"]).contains("+changed"));
}

#[test]
fn links_inside_the_git_directory_are_not_written_through() {
    let world = World::new();
    world.sync();
    let git_dir = world.copy().tree().join(".git");
    let outside = world.dir.path().join("outside");
    for link in [
        "objects",
        "objects/info",
        "objects/info/alternates",
        "objects/pack",
        "objects/e6",
        "index",
        "info",
        "refs",
    ] {
        let _ = fs::remove_dir_all(&outside);
        let at = git_dir.join(link);
        let is_file = link.ends_with("alternates") || link == "index";
        if is_file {
            write(&outside.join("target"), "precious");
            fs::remove_file(&at).unwrap();
            symlink(outside.join("target"), &at).unwrap();
        } else {
            write(&outside.join("target"), "precious");
            let _ = fs::remove_dir_all(&at);
            symlink(&outside, &at).unwrap();
        }
        // Gives the update something to write to the index.
        world.write("b", link);
        git(&world.repo(), &["add", "b"]);
        world.sync();
        let left: Vec<_> = fs::read_dir(&outside)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["target"], "{link}");
        assert_eq!(
            fs::read_to_string(outside.join("target")).unwrap(),
            "precious",
            "{link}"
        );
    }
}

#[test]
fn names_like_git_left_by_a_command_are_removed() {
    let world = World::new();
    world.sync();
    let tree = world.copy().tree();
    if tree.join(".GIT").exists() {
        return; // The filesystem doesn't tell the two apart.
    }
    write(&tree.join(".GIT/deep/file"), "x");
    write(&tree.join(".Git"), "x");
    world.sync();
    assert!(!tree.join(".GIT").exists() && !tree.join(".Git").exists());

    // Also a repository, and one that is ignored.
    git(&tree, &["init", "-q", "--bare", "other"]);
    fs::create_dir(tree.join(".GIT")).unwrap();
    fs::rename(tree.join("other"), tree.join(".GIT/.git")).unwrap();
    write(&tree.join(".giT/x.log"), "x");
    apply::hand_over(&world.copy()).unwrap();
    world.sync();
    assert!(!tree.join(".GIT").exists() && !tree.join(".giT/x.log").exists());
}

#[test]
fn a_read_only_git_directory() {
    let world = World::new();
    world.sync();
    let dir = world.copy().tree().join(".git");
    for dir in [dir.join("objects"), dir] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o500)).unwrap();
    }
    world.write("a", "changed");
    world.sync();
}

#[test]
fn an_included_file_from_an_interrupted_update_goes_away() {
    let mut world = World::new();
    world.write("target/config", "secret");
    world.sync();
    world.include = vec!["target/config".into()];
    let snapshot = world.take();
    let (blobs, objects) = world.send(&snapshot);
    let source = Source {
        blobs: &blobs,
        objects: &objects,
    };
    let there = world.copy().tree().join("target/config");
    let result = apply::apply(
        &world.copy(),
        &snapshot.manifest,
        &snapshot.git,
        source,
        &|| {
            jdx_err::ensure!(!there.exists(), "stop");
            Ok(())
        },
    );
    assert!(result.is_err() && there.exists());
    world.include.clear();
    world.sync();
    assert!(!there.exists());
}

#[test]
fn directories_that_a_command_made_read_only() {
    let world = World::new();
    world.write("dir/deep/changed", "1");
    world.write("dir/deep/removed", "1");
    world.write("dir/sub/x", "1");
    world.sync();
    let tree = world.copy().tree();
    write(&tree.join("dir/deep/extra"), "left by the command");
    git(&tree, &["init", "-q", "left/repo"]);
    for dir in ["dir/deep", "dir/sub", "dir", "left", "src", ""] {
        fs::set_permissions(tree.join(dir), fs::Permissions::from_mode(0o555)).unwrap();
    }
    world.write("dir/deep/changed", "2");
    world.write("dir/new/file", "2");
    fs::remove_file(world.repo().join("dir/deep/removed")).unwrap();
    fs::remove_dir_all(world.repo().join("dir/sub")).unwrap();
    symlink("deep", world.repo().join("dir/sub")).unwrap();
    world.sync();

    // Handing the copy over deletes files as well.
    write(&tree.join("src/run.log"), "log");
    fs::set_permissions(tree.join("src"), fs::Permissions::from_mode(0o555)).unwrap();
    apply::hand_over(&world.copy()).unwrap();
    assert_eq!(world.read_copy("src/run.log"), None);
}

#[test]
fn handing_over_a_copy_that_became_a_link() {
    let world = World::new();
    world.sync();
    let outside = world.dir.path().join("outside");
    write(&outside.join(".env"), "precious");
    write(&outside.join(".gitignore"), ".env\n");
    fs::remove_dir_all(world.copy().tree()).unwrap();
    symlink(&outside, world.copy().tree()).unwrap();
    apply::hand_over(&world.copy()).unwrap();
    assert_eq!(
        fs::read_to_string(outside.join(".env")).unwrap(),
        "precious"
    );
    world.sync();
}

#[test]
fn git_objects_that_a_command_left_do_not_count() {
    let world = World::new();
    world.sync();
    let tree = world.copy().tree();
    let head = git(&tree, &["rev-parse", "HEAD"]);
    // The right name with other content, which Git would prefer.
    git(
        &tree,
        &["commit", "-q", "--allow-empty", "--amend", "-m", "other"],
    );
    let other = git(&tree, &["rev-parse", "HEAD"]);
    let object =
        |name: &str| tree.join(format!(".git/objects/{}/{}", &name[..2], name[2..].trim()));
    let content = fs::read(object(&other)).unwrap();
    let forged = object(&head);
    fs::create_dir_all(forged.parent().unwrap()).unwrap();
    fs::write(&forged, content).unwrap();
    // Also what the index remembers about a directory that only the copy has.
    world.write("staged", "x");
    git(&world.repo(), &["add", "staged"]);
    world.sync();
    git(&tree, &["write-tree"]);
    world.sync();
}

#[test]
fn a_file_name_that_looks_like_a_line_of_git() {
    let world = World::new();
    world.write(":a b c NOT_AN_OBJECT", "x");
    git(&world.repo(), &["add", "-A"]);
    world.sync();
}

#[test]
fn a_repository_that_keeps_links_as_files() {
    let world = World::new();
    let link = world.repo().join("link");
    symlink("a", &link).unwrap();
    world.commit("link");
    git(&world.repo(), &["config", "core.symlinks", "false"]);
    fs::remove_file(&link).unwrap();
    world.write("link", "a");
    assert_eq!(git(&world.repo(), &["status", "--porcelain"]), "");
    world.sync();
}

#[test]
fn git_settings_in_the_worker_s_environment_do_not_count() {
    // Only this one process may see them, so this runs the test binary again.
    const INSIDE: &str = "ENTREPOT_TEST_INSIDE";
    if std::env::var_os(INSIDE).is_none() {
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "git_settings_in_the_worker_s_environment_do_not_count",
            ])
            .env(INSIDE, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
        return;
    }
    let world = World::new();
    world.sync();
    let snapshot = world.take();
    write(&world.copy().tree().join("left"), "by a command");
    let rules = world.dir.path().join("rules");
    fs::write(&rules, "left\n").unwrap();
    // SAFETY: this process runs one test, and no other thread uses the
    // environment.
    unsafe {
        std::env::set_var("GIT_CONFIG_COUNT", "1");
        std::env::set_var("GIT_CONFIG_KEY_0", "core.excludesFile");
        std::env::set_var("GIT_CONFIG_VALUE_0", &rules);
    }
    world.apply(&snapshot);
    assert_eq!(world.read_copy("left"), None);
}

#[test]
fn content_that_a_command_put_there_first_still_counts_as_new() {
    let world = World::new();
    world.sync();
    let tree = world.copy().tree();
    write(&tree.join("target/output"), "built from `a` = one");
    // The command leaves what the next snapshot has, with an old time, as
    // `cp -p` does. Nothing was built from it.
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    for path in ["a", "new"] {
        write(&tree.join(path), "two\n");
        let file = fs::File::options()
            .write(true)
            .open(tree.join(path))
            .unwrap();
        file.set_modified(old).unwrap();
        world.write(path, "two\n");
    }
    world.sync();
    for path in ["a", "new"] {
        assert!(world.mtime(path) > world.mtime("target/output"), "{path}");
    }
}

#[test]
fn a_file_outside_the_copy_keeps_its_mode() {
    let world = World::new();
    world.sync();
    let outside = world.dir.path().join("outside");
    let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
    write(&outside, "one\n");
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
    let copy = world.copy().tree().join("a");
    for lost in [false, true] {
        fs::remove_file(&copy).unwrap();
        fs::hard_link(&outside, &copy).unwrap();
        if lost {
            fs::remove_file(world.copy().dir.join("state")).unwrap();
        }
        world.sync();
        assert_eq!(mode(&outside), 0o600);
    }
}

#[test]
fn settings_in_any_spelling_that_git_knows() {
    let world = World::new();
    for (line, expected) in [
        ("filemode = -1", "true"),
        ("filemode", "true"),
        ("filemode = off", "false"),
        ("filemode = off\n\tfilemode = Yes", "true"),
    ] {
        let config = world.repo().join(".git/config");
        let before = fs::read_to_string(&config).unwrap();
        fs::write(&config, format!("{before}[core]\n\t{line}\n")).unwrap();
        world.sync();
        let found = git(
            &world.copy().tree(),
            &["config", "--type=bool", "core.filemode"],
        );
        assert_eq!(found.trim(), expected, "{line}");
        fs::write(&config, before).unwrap();
    }
}

/// Whether the disk takes `a` and `A` for the same name.
fn folds_case(dir: &Path) -> bool {
    !holds(dir, b"probe", b"PROBE")
}

/// Whether the disk can have files with both names in one directory. A disk can
/// tell `a` from `A` and still take two ways to write `é` for the same name.
fn holds(dir: &Path, one: &[u8], other: &[u8]) -> bool {
    let dir = tempfile::tempdir_in(dir).unwrap();
    let [one, other] = [one, other].map(|name| dir.path().join(OsStr::from_bytes(name)));
    fs::write(one, "").unwrap();
    !other.exists() && fs::write(other, "").is_ok()
}

/// A snapshot in which `path` is also there as `other`, which the disk here may
/// not be able to hold.
fn with_twin(mut snapshot: Snapshot, path: &str, other: &[u8]) -> Snapshot {
    let kind = snapshot.manifest.get(path.as_bytes()).unwrap().kind.clone();
    let path = RelPath::new(other).unwrap();
    let mut entries = snapshot.manifest.entries().to_vec();
    entries.push(Entry { path, kind });
    snapshot.manifest = Manifest::new(entries).unwrap();
    snapshot
}

#[test]
fn a_snapshot_that_the_disk_cannot_hold_is_an_error() {
    let world = World::new();
    world.write("dir/\u{e9}", "x");
    world.write("dir/stra\u{df}e", "x");
    world.sync();
    let cases: [(&str, &[u8], &str); 6] = [
        ("a", b"A", "are the same file"),
        ("src/lib.rs", b"SRC/other.rs", "are the same file"),
        ("src/lib.rs", b"src/LIB.rs", "are the same file"),
        // Another way to write the same letter, and one that has two capitals.
        ("dir/\u{e9}", "dir/e\u{301}".as_bytes(), "are the same file"),
        ("dir/stra\u{df}e", b"dir/STRASSE", "are the same file"),
        ("a", b"dir/\xff", "can't store the name"),
    ];
    for (path, other, message) in cases {
        let (blobs, objects) = world.send(&world.take());
        let source = Source {
            blobs: &blobs,
            objects: &objects,
        };
        let twin = with_twin(world.take(), path, other);
        let result = apply::apply(&world.copy(), &twin.manifest, &twin.git, source, &|| Ok(()));
        let name = String::from_utf8_lossy(other);
        // The first parts that differ. For `a` and `dir/\xff` it is the last one.
        let parts = |path: &[u8]| -> Vec<Vec<u8>> {
            path.split(|b| *b == b'/').map(<[u8]>::to_vec).collect()
        };
        let (ours, theirs) = (parts(path.as_bytes()), parts(other));
        let differ = ours.iter().zip(&theirs).find(|(a, b)| a != b).unwrap();
        let fits = if message.contains("store") {
            holds(world.dir.path(), b"a", theirs.last().unwrap())
        } else {
            holds(world.dir.path(), differ.0, differ.1)
        };
        if !fits {
            let error = result.unwrap_err();
            assert!(error.is::<BadName>(), "{name}: {error}");
            assert!(error.to_string().contains(message), "{name}: {error}");
        } else {
            result.unwrap();
            let there = |path: &[u8]| {
                let path = Path::new(OsStr::from_bytes(path));
                fs::read(world.copy().tree().join(path)).unwrap()
            };
            assert_eq!(there(path.as_bytes()), there(other), "{name}");
        }
        // Nothing of it stays, and the next one is fine.
        world.sync();
    }
}

#[test]
fn a_link_with_another_spelling_of_a_directory_does_not_lead_outside() {
    let world = World::new();
    world.sync();
    let outside = world.dir.path().join("outside");
    write(&outside.join("d/x"), "outside");
    // A directory that a command left, where the snapshot has a link and, to a
    // disk that folds case, also a directory.
    fs::create_dir_all(world.copy().tree().join("link/d")).unwrap();
    symlink(&outside, world.repo().join("LINK")).unwrap();
    // Such a link is only sent if Git tracks it.
    world.commit("link");
    let (blobs, objects) = world.send(&world.take());
    let source = Source {
        blobs: &blobs,
        objects: &objects,
    };
    let twin = with_twin(world.take(), "a", b"link/d/x");
    assert!(twin.manifest.get(b"LINK").is_some());
    let result = apply::apply(&world.copy(), &twin.manifest, &twin.git, source, &|| Ok(()));
    assert_eq!(result.is_err(), folds_case(world.dir.path()));
    assert_eq!(fs::read_to_string(outside.join("d/x")).unwrap(), "outside");
}

#[test]
fn a_file_with_another_spelling_and_another_name() {
    let world = World::new();
    world.sync();
    let tree = world.copy().tree();
    fs::rename(tree.join("a"), tree.join("A")).unwrap();
    // Several, since any of them could be taken for the other spelling.
    for i in 0..8 {
        fs::hard_link(tree.join("A"), tree.join(format!("link{i}"))).unwrap();
    }
    world.sync();
    assert_eq!(files(&world.repo()), files(&tree));

    // The snapshot has two more spellings of it, which has to be the error.
    world.write("ab", "x");
    world.sync();
    fs::rename(tree.join("ab"), tree.join("aB")).unwrap();
    fs::hard_link(tree.join("aB"), tree.join("link")).unwrap();
    let (blobs, objects) = world.send(&world.take());
    let source = Source {
        blobs: &blobs,
        objects: &objects,
    };
    let twin = with_twin(world.take(), "ab", b"AB");
    let result = apply::apply(&world.copy(), &twin.manifest, &twin.git, source, &|| Ok(()));
    if folds_case(world.dir.path()) {
        let error = result.unwrap_err();
        assert!(error.is::<BadName>(), "{error}");
    } else {
        result.unwrap();
    }
}

#[test]
fn names_that_a_command_spelled_differently() {
    let world = World::new();
    world.write(".gitignore", "/target\n*.log\n");
    world.write("caf\u{e9}/x", "x");
    world.sync();
    let tree = world.copy().tree();
    let rename = |from: &str, to: &str| fs::rename(tree.join(from), tree.join(to)).unwrap();
    let folds = folds_case(world.dir.path());
    if folds {
        write(&tree.join("src/out.log"), "built");
    }
    let before = world.mtime("src/lib.rs");
    rename("a", "A");
    rename("src/lib.rs", "src/Lib.rs");
    rename("src", "Src");
    rename("caf\u{e9}", "cafe\u{301}");
    world.sync();
    if folds {
        // It is the same directory, so what was built there is still good.
        assert_eq!(world.read_copy("src/out.log").as_deref(), Some("built"));
        assert_eq!(world.mtime("src/lib.rs"), before);
    }
    assert_eq!(world.sync(), NOTHING);
}

#[test]
fn names_that_differ_only_in_case() {
    let world = World::new();
    if folds_case(world.dir.path()) {
        eprintln!("skipped: the disk doesn't tell case apart");
        return;
    }
    world.write("A", "x");
    world.commit("second");
    git(&world.repo(), &["config", "core.ignorecase", "true"]);
    world.sync();
    let tree = world.copy().tree();
    let setting = |dir: &Path| git(dir, &["config", "core.ignorecase"]);
    assert_eq!(setting(&tree), "true\n");
    // The setting hides this one from Git, but not from a command.
    write(&tree.join("SRC/lib.rs"), "left by a command");
    world.sync();
    assert!(!tree.join("SRC").exists());

    // It hides files here, too. They are not silently missing.
    write(&world.repo().join("sub/f"), "x");
    world.commit("third");
    for path in ["B", "b", "SUB/f", "SUB/x.log"] {
        world.write(path, "x");
    }
    let snapshot = world.take();
    let sent = |path: &str| snapshot.manifest.get(path.as_bytes()).is_some();
    for path in ["b", "B", "SUB/f"] {
        assert_ne!(
            sent(path),
            snapshot.left_out.contains(&path.to_owned()),
            "{path}"
        );
    }
    assert!(!sent("SUB/f") && !sent("SUB/x.log"));

    // Someone may have a file of this name, which says nothing about the disk.
    write(&world.repo().join(".git/head"), "");
    assert_eq!(world.take().left_out, snapshot.left_out);

    git(&world.repo(), &["config", "--unset", "core.ignorecase"]);
    world.sync();
    assert_eq!(world.read_copy("SUB/f").as_deref(), Some("x"));
    assert_eq!(setting(&tree), "false\n");
}

#[test]
fn an_index_with_names_that_differ_only_in_case() {
    let world = World::new();
    if folds_case(world.dir.path()) {
        eprintln!("skipped: the disk doesn't tell case apart");
        return;
    }
    for path in ["X", "x", "Y", "y"] {
        world.write(path, path);
    }
    git(&world.repo(), &["add", "X", "x"]);
    git(&world.repo(), &["add", "-N", "Y", "y"]);
    git(&world.repo(), &["config", "core.ignorecase", "true"]);
    assert!(git(&world.repo(), &["ls-files"]).ends_with("X\nY\na\nsrc/lib.rs\nx\ny\n"));
    world.sync();
}

#[test]
fn a_renamed_file_is_not_named_as_left_out() {
    let world = World::new();
    let content = "long enough for Git to see that it is the same\n".repeat(5);
    world.write("!! secret", &content);
    world.commit("second");
    git(&world.repo(), &["mv", "!! secret", "renamed"]);
    assert_eq!(world.take().left_out, [] as [&str; 0]);
    world.sync();
}

#[test]
fn a_file_replaced_before_it_is_read() {
    let world = World::new();
    // Git runs this for `diff-index`, which comes after the files are listed
    // and before they are read.
    let script = world.dir.path().join("replace");
    git(
        &world.repo(),
        &["config", "core.fsmonitor", script.to_str().unwrap()],
    );
    let _socket = UnixListener::bind(world.dir.path().join("socket")).unwrap();
    for (replace, expected) in [
        ("mkdir a; echo x >a/below", Some("a/below")),
        ("mkfifo a", None),
        ("mv ../socket a", None),
    ] {
        let a = world.repo().join("a");
        let _ = fs::remove_file(&a).or_else(|_| fs::remove_dir_all(&a));
        world.write("a", "read by nobody\n");
        write(
            &script,
            &format!(
                "#!/bin/sh\ncase $(ps -o args= -p $PPID) in *diff-index*)\n\
                 [ -f a ] && {{ rm a; {replace}; }} ;;\nesac\nexit 1\n"
            ),
        );
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let snapshot = world.take();
        assert!(!world.repo().join("a").is_file(), "it was replaced");
        let found = snapshot
            .manifest
            .entries()
            .iter()
            .map(|entry| entry.path.to_string())
            .find(|path| path.starts_with('a'));
        assert_eq!(found.as_deref(), expected);
        world.apply(&snapshot);
        assert_eq!(
            world.copy().tree().join("a").exists(),
            expected.is_some(),
            "{replace}"
        );
    }
}

#[test]
fn a_file_from_1970_is_not_taken_for_one_that_was_written_here() {
    let world = World::new();
    world.sync();
    let tree = world.copy().tree();
    write(&tree.join("target/output"), "built without `new`");
    write(&tree.join("new"), "x");
    let file = fs::File::options().write(true).open(tree.join("new"));
    file.unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
    world.write("new", "x");
    let snapshot = world.take();
    let (blobs, objects) = world.send(&snapshot);
    let source = Source {
        blobs: &blobs,
        objects: &objects,
    };
    // The update notes what it is going to write, and is interrupted there.
    let result = apply::apply(
        &world.copy(),
        &snapshot.manifest,
        &snapshot.git,
        source,
        &|| Err(jdx_err::err!("stop")),
    );
    assert!(result.is_err());
    world.sync();
    assert!(world.mtime("new") > world.mtime("target/output"));
}

#[test]
fn a_socket_that_appears_during_the_snapshot_is_named() {
    let world = World::new();
    fs::remove_file(world.repo().join("a")).unwrap();
    let _socket = UnixListener::bind(world.dir.path().join("socket")).unwrap();
    // Git runs this for `diff-index`, between the two listings.
    let script = world.dir.path().join("replace");
    write(
        &script,
        "#!/bin/sh\ncase $(ps -o args= -p $PPID) in *diff-index*)\n\
         [ -e a ] || mv ../socket a ;;\nesac\nexit 1\n",
    );
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    git(
        &world.repo(),
        &["config", "core.fsmonitor", script.to_str().unwrap()],
    );
    let snapshot = world.take();
    assert!(snapshot.manifest.get(b"a").is_none());
    assert_eq!(snapshot.left_out, ["a"]);
}

#[test]
fn a_project_may_be_called_like_a_file_of_the_copy() {
    let mut world = World::new();
    for name in ["state", "incoming", "scan.git", "work"] {
        world.name = name.into();
        world.write("a", name);
        world.sync();
        world.write("a", "changed");
        // Not everything again, so what was recorded is still there.
        assert_eq!(world.sync().written, 1, "{name}");
        remove_all(&world.copy().dir).unwrap();
    }
}

#[test]
fn a_link_above_the_worktree_is_not_followed() {
    let world = World::new();
    world.write("a", "one");
    world.write(".gitignore", "*.ignored\n");
    world.sync();
    let work = world.copy().tree().parent().unwrap().to_owned();
    let outside = world.dir.path().join("outside");
    let theirs = outside.join(world.copy().tree().file_name().unwrap());
    let replace = || {
        remove_all(&outside).unwrap();
        // With all that makes it look like the worktree.
        fs::rename(&work, &outside).unwrap();
        write(&theirs.join("b.ignored"), "theirs");
        write(&theirs.join("a"), "theirs");
        symlink(&outside, &work).unwrap();
    };
    let unchanged = || {
        for file in ["a", "b.ignored"] {
            assert_eq!(fs::read_to_string(theirs.join(file)).unwrap(), "theirs");
        }
        assert!(fs::symlink_metadata(&work).unwrap().is_dir());
    };

    replace();
    world.sync();
    unchanged();

    replace();
    apply::hand_over(&world.copy()).unwrap();
    world.sync();
    unchanged();
}

#[test]
fn a_link_in_a_read_only_copy_is_not_followed() {
    let world = World::new();
    world.sync();
    let dir = world.copy().dir;
    let outside = world.dir.path().join("outside");
    write(&outside.join("repo/precious"), "x");
    for round in 0..2 {
        fs::rename(dir.join("work"), dir.join(format!("old{round}"))).unwrap();
        symlink(&outside, dir.join("work")).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        if round == 1 {
            apply::hand_over(&world.copy()).unwrap();
        }
        world.sync();
        assert!(outside.join("repo/precious").exists());
    }
}

#[test]
fn a_link_in_place_of_the_copy_is_not_written_through() {
    let world = World::new();
    world.sync();
    let copy = world.copy();
    let outside = world.dir.path().join("outside");
    fs::rename(&copy.dir, &outside).unwrap();
    symlink(&outside, &copy.dir).unwrap();
    let before = fs::read(outside.join("state")).unwrap();
    // The command that did it has ended.
    let _ = apply::finished(&copy);
    assert_eq!(fs::read(outside.join("state")).unwrap(), before);
}

#[test]
fn files_of_the_copy_that_a_command_replaced_are_made_again() {
    let world = World::new();
    world.write(".gitignore", "*.ignored\n");
    world.sync();
    let dir = world.copy().dir;
    let outside = world.dir.path().join("outside");
    let files = ["HEAD", "config", "info/exclude", "state"];
    for file in files {
        write(&outside.join(file), "theirs");
    }
    let unchanged = |what: &str| {
        for file in files {
            let text = fs::read_to_string(outside.join(file)).unwrap();
            assert_eq!(text, "theirs", "{what}: {file}");
        }
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 4, "{what}");
    };
    let whole = || symlink(&outside, dir.join("scan.git")).unwrap();
    let parts = || {
        fs::create_dir_all(dir.join("scan.git/info")).unwrap();
        for file in &files[..3] {
            symlink(outside.join(file), dir.join("scan.git").join(file)).unwrap();
        }
    };
    let replace: [(&str, &dyn Fn()); 2] = [("whole", &whole), ("parts", &parts)];
    for (what, replace) in replace {
        for hand_over in [false, true] {
            remove_all(&dir.join("scan.git")).unwrap();
            replace();
            fs::remove_file(dir.join("state")).unwrap();
            symlink(outside.join("state"), dir.join("state")).unwrap();
            write(&world.copy().tree().join("b.ignored"), "from before");
            apply::finished(&world.copy()).unwrap();
            if hand_over {
                apply::hand_over(&world.copy()).unwrap();
                assert_eq!(world.read_copy("b.ignored"), None, "{what}");
            }
            world.write("a", &format!("{what} {hand_over}"));
            world.apply(&world.take());
            assert_eq!(world.read_copy("a"), Some(format!("{what} {hand_over}")));
            unchanged(what);
        }
    }
    // Git doesn't take it for a repository then.
    for part in ["objects", "refs", "info"] {
        remove_all(&dir.join("scan.git").join(part)).unwrap();
        write(&dir.join("scan.git").join(part), "a file");
        apply::hand_over(&world.copy()).unwrap();
        world.apply(&world.take());
    }
    // Reading it would wait forever.
    fs::remove_file(dir.join("state")).unwrap();
    let made = Command::new("mkfifo").arg(dir.join("state")).status();
    assert!(made.unwrap().success());
    apply::finished(&world.copy()).unwrap();
    world.apply(&world.take());
}

#[test]
fn git_storage_appears_complete() {
    let world = World::new();
    let state = world.take().git;
    let dir = world.dir.path().join("storage");
    fs::create_dir(&dir).unwrap();
    // Kept open, so that nothing else gets its number.
    let empty = fs::File::open(&dir).unwrap();
    Objects::open(&dir, &state).unwrap();
    assert!(dir.join("HEAD").exists());
    // Another run could use a directory that is filled bit by bit too early.
    // This one was replaced by a complete one.
    let (before, after) = (empty.metadata().unwrap(), fs::metadata(&dir).unwrap());
    assert_ne!(before.ino(), after.ino());
}

#[test]
fn first_runs_at_once_share_git_storage() {
    let world = World::new();
    let state = world.take().git;
    for round in 0..15 {
        let dir = world.dir.path().join(format!("storage-{round}"));
        let begin = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    begin.wait();
                    Objects::open(&dir, &state).unwrap();
                });
            }
        });
        assert!(dir.join("HEAD").exists());
    }
    let names = fs::read_dir(world.dir.path()).unwrap().flatten();
    let left = names.filter(|e| e.file_name().to_string_lossy().contains(".tmp"));
    assert_eq!(left.count(), 0);
}
