use entrepot_core::protocol::SILENCE;
use std::fs;
use std::io::{BufRead as _, BufReader};
use std::os::unix::fs::symlink;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Output, Stdio};
use std::sync::MutexGuard;
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// A machine with a repository, and a worker.
pub struct World {
    pub dir: TempDir,
    /// Put in front of what runs on the worker.
    pub wrapper: String,
    /// For sockets, whose paths have to be short wherever `dir` is.
    pub runtime: TempDir,
    /// entrepot's directory on the worker, if it isn't in `dir`.
    pub elsewhere: Option<TempDir>,
    /// Held while `elsewhere` is on a disk that only one test can use. Fields
    /// are dropped in order, so its files are gone before the next test starts.
    pub alone: Option<MutexGuard<'static, ()>>,
}

pub struct Result {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl From<Output> for Result {
    fn from(out: Output) -> Self {
        Self {
            code: out.status.code().expect("entrepot was killed"),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }
}

impl World {
    pub fn new() -> Self {
        let world = Self {
            dir: tempfile::tempdir().unwrap(),
            wrapper: String::new(),
            runtime: tempfile::tempdir_in("/tmp").unwrap(),
            elsewhere: None,
            alone: None,
        };
        let path = |name: &str| world.dir.path().join(name);
        for dir in ["bin", "home", "worker", "repo"] {
            fs::create_dir(path(dir)).unwrap();
        }
        let ssh = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/run/ssh.sh");
        symlink(ssh, path("bin/ssh")).unwrap();
        world.write("home/.config/entrepot/config.toml", "worker = 'oak'\n");
        // Whatever machine runs the tests, it can have little of anything.
        world.worker_config("min_free = '1MiB'\nmin_free_memory = '1MiB'\nmax_jobs = 4\n");
        world.write("repo/file", "one\n");
        world.write("repo/.gitignore", "/target\n*.ignored\n");
        world.git(&["init", "-q", "-b", "main"]);
        world.commit();
        world
    }

    pub fn repo(&self) -> PathBuf {
        self.dir.path().join("repo")
    }

    /// entrepot's directory on the worker.
    pub fn root(&self) -> PathBuf {
        match &self.elsewhere {
            Some(dir) => dir.path().to_owned(),
            None => self.dir.path().join("worker/.cache/entrepot"),
        }
    }

    pub fn write(&self, path: &str, content: &str) {
        let path = self.dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    pub fn worker_config(&self, text: &str) {
        self.write("worker/.config/entrepot/worker.toml", text);
    }

    pub fn git(&self, args: &[&str]) -> String {
        let mut git = Command::new("git");
        // In a Git hook they name the repository that is being committed to.
        for (name, _) in std::env::vars_os() {
            if name.as_encoded_bytes().starts_with(b"GIT_") {
                git.env_remove(name);
            }
        }
        let out = git
            .current_dir(self.repo())
            .args(["-c", "user.name=a", "-c", "user.email=a@example.com"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    pub fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-qm", "commit"]);
    }

    pub fn entrepot(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_entrepot"));
        let path = std::env::var("PATH").unwrap();
        let bin = self.dir.path().join("bin");
        // The toolchain itself: rustup's proxies need the real home.
        let cargo = std::env::var_os("CARGO").map(PathBuf::from).unwrap();
        command
            .args(args)
            .current_dir(self.repo())
            .env_clear()
            .env("HOME", self.dir.path().join("home"))
            .env("PATH", format!("{}:{path}", bin.display()))
            .env("XDG_RUNTIME_DIR", self.runtime.path())
            .env("WRAPPER", &self.wrapper)
            .env("WORKER_HOME", self.dir.path().join("worker"))
            .env(
                "WORKER_PATH",
                format!("{}:/usr/bin:/bin", cargo.parent().unwrap().display()),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    pub fn run(&self, command: &[&str]) -> Result {
        self.run_with(&[], command)
    }

    pub fn run_with(&self, flags: &[&str], command: &[&str]) -> Result {
        let args = [&["run"], flags, &["--"], command].concat();
        self.entrepot(&args).output().unwrap().into()
    }

    pub fn sh(&self, script: &str) -> Result {
        self.run(&["sh", "-c", script])
    }

    pub fn start(&self, script: &str) -> Child {
        // A group of its own, as an interactive shell does it.
        self.entrepot(&["run", "--", "sh", "-c", script])
            .process_group(0)
            .spawn()
            .unwrap()
    }

    /// Start a command that says when it is ready.
    pub fn start_ready(&self, script: &str) -> Child {
        let mut child = self.start(script);
        wait_ready(&mut child);
        child
    }

    /// Part of a script that waits until [`World::open_gate`].
    pub fn gate(&self) -> String {
        let gate = self.dir.path().join("gate");
        let _ = fs::remove_file(&gate);
        format!("while [ ! -e '{}' ]; do sleep 0.02; done", gate.display())
    }

    pub fn open_gate(&self) {
        self.write("gate", "");
    }

    /// A command in another worktree of the repository.
    pub fn command_in(&self, dir: &Path, script: &str) -> Command {
        let mut command = self.entrepot(&["run", "--", "sh", "-c", script]);
        command
            .current_dir(dir)
            .process_group(0)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    /// Paths that match in the copies on the worker.
    pub fn in_copies(&self, name: &str) -> Vec<PathBuf> {
        let projects = fs::read_dir(self.root().join("projects")).into_iter();
        projects
            .flatten()
            .flatten()
            .flat_map(|project| fs::read_dir(project.path()).unwrap())
            .map(|copy| copy.unwrap().path().join("work/repo").join(name))
            .filter(|path| path.exists())
            .collect()
    }

    pub fn copies(&self) -> usize {
        self.in_copies(".git").len()
    }

    /// Processes that this world's commands left on the worker, by a word in
    /// their command line that only they have.
    pub fn alive(&self, word: &str) -> Vec<i32> {
        processes(|cmdline| cmdline.contains(word) && !cmdline.contains("entrepot"))
    }
}

/// Wait until the command prints `ready`.
#[track_caller]
pub fn wait_ready(child: &mut Child) {
    let mut line = String::new();
    // Left open: closing it would tell the command to stop.
    let mut out = BufReader::new(child.stdout.take().unwrap());
    out.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    child.stdout = Some(out.into_inner());
}

/// The processes on the worker that serve this world.
pub fn servers(world: &World) -> Vec<i32> {
    let root = world.root().display().to_string();
    processes(|c| c.contains(&root) && c.contains("worker\0--root"))
}

pub fn processes(matches: impl Fn(&str) -> bool) -> Vec<i32> {
    let mut found = Vec::new();
    for entry in fs::read_dir("/proc").unwrap().flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        let cmdline = fs::read(entry.path().join("cmdline")).unwrap_or_default();
        if matches(&String::from_utf8_lossy(&cmdline)) {
            found.push(pid);
        }
    }
    found
}

pub fn signal(pid: u32, signal: i32) {
    // SAFETY: no memory is involved.
    assert_eq!(unsafe { libc::kill(pid as i32, signal) }, 0);
}

/// Signal a process started by [`World::start`] and what it started here.
pub fn signal_group(pid: u32, signal: i32) {
    // SAFETY: no memory is involved.
    assert_eq!(unsafe { libc::kill(-(pid as i32), signal) }, 0);
}

/// Read what a run says until a line contains `text`. Returns the lines so far
/// and what is still to come.
#[track_caller]
pub fn read_until(child: &mut Child, text: &str) -> (String, BufReader<ChildStderr>) {
    let mut err = BufReader::new(child.stderr.take().unwrap());
    let mut lines = String::new();
    while !lines.contains(text) {
        assert_ne!(err.read_line(&mut lines).unwrap(), 0, "{lines}");
    }
    (lines, err)
}

/// Wait for something that has to happen soon, at most a while after a silent
/// connection counts as lost.
#[track_caller]
pub fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < SILENCE + Duration::from_secs(15),
            "never: {what}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn finish(child: Child) -> Result {
    child.wait_with_output().unwrap().into()
}
