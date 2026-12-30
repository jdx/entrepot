//! Reaching the worker, and putting entrepot there the first time.

use crate::config::Worker;
use crate::run::{failure_code, say};
use entrepot_core::protocol::{CHUNK, MAGIC, NEED_BINARY, STARTUP};
use entrepot_core::{Hash, sh_quote};
use jdx_err::{Context as _, Result, bail, ensure};
use std::ffi::CStr;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write as _};
use std::os::unix::fs::DirBuilderExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

pub struct Connection {
    pub child: Child,
    pub stdin: ChildStdin,
    pub stdout: BufReader<ChildStdout>,
    pub errors: Errors,
}

/// There was no answer, so nothing happened on the worker.
#[derive(Debug)]
pub struct Unreachable(String);

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for Unreachable {}

/// What `ssh` said, which is only of interest when something goes wrong.
#[derive(Clone, Default)]
pub struct Errors(Arc<Mutex<Vec<u8>>>);

impl Errors {
    fn collect(mut from: impl Read + Send + 'static) -> Self {
        let errors = Self::default();
        let to = errors.clone();
        // Not joined: a shared connection keeps stderr open after we are done.
        std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(n @ 1..) = from.read(&mut buffer) {
                let mut text = to.0.lock().unwrap();
                text.extend(&buffer[..n]);
                let excess = text.len().saturating_sub(16 * 1024);
                text.drain(..excess);
            }
        });
        errors
    }

    /// The last lines, indented, after a line break; empty without any.
    pub fn tail(&self) -> String {
        // They may arrive just after the end of stdout.
        std::thread::sleep(Duration::from_millis(100));
        let text = self.0.lock().unwrap();
        let text = String::from_utf8_lossy(&text);
        let lines: Vec<_> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let tail = &lines[lines.len().saturating_sub(10)..];
        tail.iter().map(|line| format!("\n    {line}")).collect()
    }
}

/// Where `ssh` keeps the socket of a connection that runs share. Signing in can
/// take a second; using an open connection takes milliseconds.
fn control_dir() -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".cache")))?
        .join("entrepot");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .ok()?;
    // `%C` becomes 40 characters, ssh adds 17 more while it creates the socket,
    // and a socket's path can't be longer than about 100. It is also a format.
    let text = dir.to_str()?;
    (text.len() < 45 && !text.contains(['%', ' ', '"', '$'])).then_some(dir)
}

fn system() -> Result<String> {
    // SAFETY: an all-zero `utsname` is a valid value of that plain C struct.
    let mut name: libc::utsname = unsafe { std::mem::zeroed() };
    // SAFETY: `name` is writable for the call.
    ensure!(unsafe { libc::uname(&raw mut name) } == 0, "uname failed");
    // SAFETY: `uname` ends each field with NUL.
    let text = |field: &[libc::c_char]| unsafe {
        CStr::from_ptr(field.as_ptr())
            .to_string_lossy()
            .into_owned()
    };
    Ok(format!("{} {}", text(&name.sysname), text(&name.machine)))
}

/// From the build script, which checks that it is the same build. Empty if there
/// was none.
static MACOS_PROGRAM: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/macos"));

/// What to run on a worker of the kind that `theirs` names.
fn program_for<'a>(theirs: &str, ours: &str, own: &'a [u8], macos: &'a [u8]) -> Result<&'a [u8]> {
    if theirs == ours {
        return Ok(own);
    }
    ensure!(
        theirs == "Darwin arm64",
        "it runs {theirs}, and this entrepot was built for {ours}"
    );
    ensure!(
        !macos.is_empty(),
        "it runs {theirs}, and this entrepot was built without the program for that. `mise run install` in a checkout of entrepot builds both"
    );
    Ok(macos)
}

/// Start entrepot on the worker, copying this very program there if needed, so
/// that both ends are always the same build.
///
/// On another system it is that system's program, and named after this one all
/// the same: this one contains it.
///
/// `ln` doesn't replace a copy that another run made meanwhile. That run may
/// still need to find its own program by its path.
fn script(worker: &Worker, hash: &Hash) -> String {
    let root = worker.shell_root();
    let need = String::from_utf8_lossy(NEED_BINARY).replace('\0', "\\0");
    let script = format!(
        r#"r={root}; b=$r/bin/entrepot-{hash}
if [ ! -x "$b" ]; then
  printf '{need}%s\n' "$(uname -sm)"
  read -r answer size && [ "$answer" = send ] || exit 1
  umask 077
  mkdir -p "$r/bin" && head -c "$size" >"$b.$$" && [ "$(wc -c <"$b.$$")" -eq "$size" ] &&
    chmod 700 "$b.$$" && {{ ln "$b.$$" "$b" 2>/dev/null || [ -x "$b" ] || mv "$b.$$" "$b"; }} ||
    {{ rm -f "$b.$$"; exit 1; }}
  rm -f "$b.$$"
fi
exec "$b" worker --root "$r""#,
        hash = &hash.hex()[..16],
    );
    format!("sh -c {}", sh_quote(&script))
}

/// What to do when a worker stops answering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnStall {
    /// End this process, whatever else it is stuck in.
    Exit,
    /// Return an error, because another worker can be asked.
    Fail,
}

/// Gives up on a worker that takes more than [`STARTUP`] for one step before it
/// is ready. `ssh` only notices when the machine itself is gone.
#[derive(Clone)]
struct Patience(Arc<Mutex<Option<Instant>>>);

impl Patience {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Some(Instant::now()))))
    }

    fn is_over(&self) -> bool {
        self.0
            .lock()
            .unwrap()
            .is_some_and(|t| t.elapsed() > STARTUP)
    }

    /// End this process when it is over.
    fn or_exit(&self, worker: &str, ssh: &Child, errors: &Errors) {
        let (watched, worker, errors) = (Arc::clone(&self.0), worker.to_owned(), errors.clone());
        let ssh = ssh.id() as libc::pid_t;
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(200));
                // Kept until the end, so that a step can't finish meanwhile.
                let since = watched.lock().unwrap();
                match *since {
                    None => return,
                    Some(since) if since.elapsed() <= STARTUP => {}
                    // The main thread is stuck, so end it all here.
                    Some(_) => {
                        let message = format!(
                            "entrepot: error: {}, so the command has no result{}",
                            not_ready(&worker),
                            errors.tail()
                        );
                        // SAFETY: no memory is involved. Nobody has waited for
                        // it yet, so no other process has its number.
                        unsafe { libc::kill(ssh, libc::SIGKILL) };
                        // Writing it takes forever if nobody reads.
                        let (said, wait) = mpsc::channel();
                        std::thread::spawn(move || {
                            say(&message);
                            let _ = said.send(());
                        });
                        let _ = wait.recv_timeout(Duration::from_secs(1));
                        std::process::exit(failure_code());
                    }
                }
            }
        });
    }

    /// Another step begins.
    fn renew(&self) {
        *self.0.lock().unwrap() = Some(Instant::now());
    }

    fn end(&self) {
        *self.0.lock().unwrap() = None;
    }
}

fn not_ready(worker: &str) -> String {
    format!("worker `{worker}` did not get ready")
}

pub fn connect(worker: &Worker, on_stall: OnStall) -> Result<Connection> {
    let exe = if cfg!(target_os = "linux") {
        // Right even after the file was replaced by a newer build.
        PathBuf::from("/proc/self/exe")
    } else {
        std::env::current_exe()?
    };
    let exe = fs::read(exe).wrap_err("could not read entrepot's own program")?;
    let mut ssh = Command::new("ssh");
    ssh.args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10"])
        .args(["-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3"]);
    if let Some(dir) = control_dir() {
        ssh.args(["-o", "ControlMaster=auto", "-o", "ControlPersist=600", "-o"])
            .arg(format!("ControlPath={}/%C", dir.display()));
    }
    let mut child = ssh
        // A terminal sends Ctrl-C to the whole group in the foreground. If that
        // ended ssh, the command couldn't be told to stop. In batch mode ssh
        // doesn't need the terminal.
        .process_group(0)
        .arg(&worker.host)
        .arg(script(worker, &Hash::of(&exe)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .wrap_err("could not run ssh")?;
    let errors = Errors::collect(child.stderr.take().expect("stderr is piped"));
    let patience = Patience::new();
    if on_stall == OnStall::Exit {
        patience.or_exit(&worker.name, &child, &errors);
        let connection = get_ready(worker, child, errors, &exe, &patience);
        patience.end();
        return connection;
    }
    let ssh = child.id() as libc::pid_t;
    let (tx, rx) = mpsc::channel();
    let (theirs, same, said) = (worker.clone(), patience.clone(), errors.clone());
    // Left behind if it is stuck: something that `ssh` started can keep the
    // connection open even when `ssh` is gone.
    std::thread::spawn(move || tx.send(get_ready(&theirs, child, errors, &exe, &same)));
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(connection) => return connection,
            Err(mpsc::RecvTimeoutError::Timeout) if !patience.is_over() => {}
            Err(_) => {
                // SAFETY: no memory is involved. Nobody waits for it, so no
                // other process has its number.
                unsafe { libc::kill(ssh, libc::SIGKILL) };
                let message = format!("{}{}", not_ready(&worker.name), said.tail());
                return Err(Unreachable(message).into());
            }
        }
    }
}

/// Wait for the worker, and copy entrepot there if needed.
fn get_ready(
    worker: &Worker,
    mut child: Child,
    errors: Errors,
    exe: &[u8],
    patience: &Patience,
) -> Result<Connection> {
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    let unreachable =
        |what: &str| format!("{what} worker `{}` over ssh{}", worker.name, errors.tail());
    let Some(first) = wait_for(&mut stdout, &[MAGIC, NEED_BINARY])? else {
        return Err(Unreachable(unreachable("could not reach")).into());
    };
    if first == 1 {
        patience.renew();
        let theirs = read_line(&mut stdout)?;
        if theirs.is_empty() {
            return Err(Unreachable(unreachable("could not install entrepot on")).into());
        }
        let ours = system()?;
        let program = program_for(&theirs, &ours, exe, MACOS_PROGRAM)
            .wrap_err_with(|| format!("can't use worker `{}`", worker.name))?;
        let answer = format!("send {}\n", program.len());
        let mut parts = [answer.as_bytes()].into_iter().chain(program.chunks(CHUNK));
        let sent = parts.try_for_each(|part| {
            patience.renew();
            stdin.write_all(part)
        });
        patience.renew();
        if sent.is_err() || wait_for(&mut stdout, &[MAGIC])?.is_none() {
            return Err(Unreachable(unreachable("could not install entrepot on")).into());
        }
    }
    Ok(Connection {
        child,
        stdin,
        stdout,
        errors,
    })
}

/// Skip what the login shell prints until one of `markers`. None at the end.
fn wait_for(from: &mut impl BufRead, markers: &[&[u8]]) -> Result<Option<usize>> {
    let mut seen = Vec::new();
    for byte in from.bytes() {
        seen.push(byte?);
        if let Some(i) = markers.iter().position(|m| seen.ends_with(m)) {
            return Ok(Some(i));
        }
        if seen.len() > 64 * 1024 {
            bail!("the worker's login shell prints too much");
        }
    }
    Ok(None)
}

fn read_line(from: &mut impl BufRead) -> Result<String> {
    let mut line = Vec::new();
    for byte in from.take(200).bytes() {
        match byte? {
            b'\n' => break,
            byte => line.push(byte),
        }
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_system_gets_its_own_program() {
        let get = |theirs, macos| program_for(theirs, "Linux x86_64", b"own", macos);
        assert_eq!(get("Linux x86_64", b"mac").unwrap(), b"own");
        assert_eq!(get("Darwin arm64", b"mac").unwrap(), b"mac");
        let error = get("Darwin arm64", b"").unwrap_err().to_string();
        assert!(error.contains("built without the program"), "{error}");
        // Only for the other processor.
        assert!(get("Darwin x86_64", b"mac").is_err());
        assert!(get("Linux aarch64", b"mac").is_err());
    }

    #[test]
    fn noise_before_the_marker_is_skipped() {
        let mut from: &[u8] = b"Welcome!\n\0entrepot worker ready\nrest";
        assert_eq!(wait_for(&mut from, &[MAGIC, NEED_BINARY]).unwrap(), Some(0));
        assert_eq!(from, b"rest");
        assert_eq!(wait_for(&mut from, &[MAGIC]).unwrap(), None);
    }

    #[test]
    fn a_copy_that_another_run_uses_is_not_replaced() {
        use std::os::unix::fs::MetadataExt as _;
        let dir = tempfile::tempdir().unwrap();
        let worker = Worker {
            name: "oak".into(),
            host: "oak".into(),
            root: dir.path().join("root").to_str().unwrap().into(),
        };
        let program = b"#!/bin/sh\necho started\n";
        let hash = Hash::of(program);
        let script = script(&worker, &hash);
        let start = || {
            let mut child = Command::new("sh")
                .args(["-c", &script])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            // It has seen that there is no copy yet.
            let mut out = BufReader::new(child.stdout.take().unwrap());
            wait_for(&mut out, &[NEED_BINARY]).unwrap().unwrap();
            (child, out)
        };
        let finish = |(mut child, mut out): (Child, BufReader<ChildStdout>)| {
            let mut input = child.stdin.take().unwrap();
            writeln!(input, "send {}", program.len()).unwrap();
            input.write_all(program).unwrap();
            drop(input);
            let mut rest = String::new();
            out.read_to_string(&mut rest).unwrap();
            assert!(rest.ends_with("started\n"), "{rest}");
            assert!(child.wait().unwrap().success());
        };
        let bin = dir.path().join("root/bin");
        let copy = bin.join(format!("entrepot-{}", &hash.hex()[..16]));
        let (first, second) = (start(), start());
        finish(first);
        let before = fs::metadata(&copy).unwrap().ino();
        finish(second);
        assert_eq!(fs::metadata(&copy).unwrap().ino(), before);
        assert_eq!(fs::read_dir(bin).unwrap().count(), 1);
    }
}
