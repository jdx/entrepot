//! Running one command, and making sure that nothing of it outlives the run.

use crate::link::{Link, Stop};
use crate::process::{self, MARKER, kill_all};
use entrepot_core::protocol::{CHUNK, Exit, Stream};
use entrepot_snapshot::remove_all;
use jdx_err::Result;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write as _};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

/// How long a command gets to clean up after it was asked to stop.
const GRACE: Duration = Duration::from_secs(5);
/// How long to go on reading output that background processes hold open.
const DRAIN: Duration = Duration::from_millis(500);

pub struct Job<'a> {
    pub id: &'a str,
    pub argv: Vec<OsString>,
    pub cwd: &'a Path,
    pub env: Vec<(OsString, OsString)>,
    pub umask: u32,
    pub open_files: u64,
    pub nice: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Exit(Exit),
    /// There is no such program, or it can't be run.
    NotStarted(Exit, String),
    /// `guard` stopped it.
    Guard(String),
}

/// Become `argv`. A launcher such as `mise exec` starts this instead of the
/// command itself, so that a missing program gives the same exit code with and
/// without the launcher. Returns the exit code if that fails.
///
/// Deletes `waiting` first. While that file exists, the command certainly hasn't
/// started, so it doesn't start if the file can't be deleted.
pub fn launch(waiting: Option<&Path>, argv: &[OsString]) -> i32 {
    if let Some(waiting) = waiting
        && let Err(e) = fs::remove_file(waiting)
    {
        let _ = writeln!(
            io::stderr(),
            "entrepot: could not delete {}: {e}",
            waiting.display()
        );
        return 126;
    }
    let error = Command::new(&argv[0]).args(&argv[1..]).exec();
    // If nobody reads the message, the exit code has to say it alone.
    // SAFETY: no handler is involved, and the program that would have needed the
    // default didn't start.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    let _ = writeln!(io::stderr(), "entrepot: {}", not_started(&argv[0], &error));
    cannot_start(&error).unwrap_or(126)
}

fn not_started(program: &OsString, error: &io::Error) -> String {
    format!("could not start `{}`: {error}", program.to_string_lossy())
}

/// The exit code that a shell gives for this.
fn cannot_start(error: &io::Error) -> Option<i32> {
    match error.kind() {
        io::ErrorKind::NotFound => Some(127),
        io::ErrorKind::PermissionDenied => Some(126),
        _ => None,
    }
}

/// A directory for the command's temporary files. It is in the usual place, since
/// what is allowed can depend on the place: sandboxes on macOS often let every
/// program use `/private/tmp`. Its path is short because Unix sockets are often
/// made in it, and their paths are limited to 107 bytes, or 103 on macOS, where
/// the usual place takes 49 of them.
pub fn temp_dir(id: &str) -> PathBuf {
    let name = if cfg!(target_os = "macos") {
        "e"
    } else {
        "entrepot"
    };
    std::env::temp_dir().join(format!("{name}-{id}"))
}

impl Job<'_> {
    fn command(&self) -> Command {
        let mut command = Command::new(&self.argv[0]);
        command
            .args(&self.argv[1..])
            .current_dir(self.cwd)
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .env(MARKER, self.id)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (umask, open_files, nice) = (self.umask, self.open_files, self.nice);
        // SAFETY: only async-signal-safe calls, on values copied beforehand.
        unsafe {
            command.pre_exec(move || {
                if libc::setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                // As a shell in the foreground would, whatever started us.
                for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGHUP] {
                    libc::signal(signal, libc::SIG_DFL);
                }
                libc::umask(umask as libc::mode_t);
                libc::nice(nice);
                let mut limit = std::mem::zeroed::<libc::rlimit>();
                if libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) == 0 {
                    limit.rlim_cur = limit.rlim_max.min(open_files as libc::rlim_t);
                    libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit);
                }
                Ok(())
            });
        }
        command
    }

    /// Run a preparatory command and return its output, however it ends.
    pub fn capture(&self, link: &Link) -> Result<(bool, String)> {
        process::watch(self.id);
        let mut child = self.command().spawn()?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        let collect = |mut from: Box<dyn Read + Send>| {
            std::thread::spawn(move || {
                let mut text = Vec::new();
                let _ = from.read_to_end(&mut text);
                String::from_utf8_lossy(&text).into_owned()
            })
        };
        let (out, err) = (collect(Box::new(stdout)), collect(Box::new(stderr)));
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if let Err(stop) = link.check() {
                kill_all(self.id);
                let _ = child.wait();
                return Err(stop);
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        kill_all(self.id);
        let text = out.join().unwrap_or_default() + &err.join().unwrap_or_default();
        Ok((status.success(), text))
    }

    /// Run the command, pass its output on and wait for it to end.
    ///
    /// `guard` is called regularly; when it returns a reason, the command is
    /// stopped.
    pub fn run(
        &self,
        link: &Arc<Link>,
        guard: &mut dyn FnMut() -> Result<Option<String>>,
        progress: bool,
    ) -> Result<Outcome> {
        process::watch(self.id);
        let mut command = self.command();
        let channel = progress.then(io::pipe).and_then(Result::ok);
        if let Some((_, write)) = &channel {
            let fd = write.as_raw_fd();
            command
                .env("CLX_PROTOCOL_VERSION", "1")
                .env("CLX_PARENT_ID", "root")
                .env("CLX_PROGRESS_FD", fd.to_string());
            // SAFETY: only fcntl on the descriptor retained until after spawn.
            unsafe {
                command.pre_exec(move || {
                    if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                let message = not_started(&self.argv[0], &e);
                return match cannot_start(&e) {
                    Some(code) => Ok(Outcome::NotStarted(Exit::Code(code), message)),
                    None => Err(jdx_err::err!(message)),
                };
            }
        };
        let pid = child.id() as libc::pid_t;
        let ended = Arc::new(AtomicBool::new(false));
        let (done_tx, done) = mpsc::channel();
        let mut pumps = 2;
        if let Some((read, write)) = channel {
            drop(write);
            pumps += 1;
            let (link, ended, done) = (Arc::clone(link), Arc::clone(&ended), done_tx.clone());
            std::thread::spawn(move || {
                pump(&link, None, read.into(), &ended);
                let _ = done.send(());
            });
        }
        let pipes = [
            (Stream::Stdout, child.stdout.take().map(OwnedFd::from)),
            (Stream::Stderr, child.stderr.take().map(OwnedFd::from)),
        ];
        for (stream, pipe) in pipes {
            let pipe = pipe.expect("output is piped");
            let (link, ended, done) = (Arc::clone(link), Arc::clone(&ended), done_tx.clone());
            std::thread::spawn(move || {
                pump(&link, Some(stream), pipe, &ended);
                let _ = done.send(());
            });
        }
        let exit = wait(pid);
        let mut stops_seen = 0;
        let mut deadline: Option<Instant> = None;
        let mut stopped_by_guard = None;
        let mut checked = Instant::now();
        let exit = loop {
            match exit.recv_timeout(Duration::from_millis(50)) {
                Ok(exit) => break exit,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    jdx_err::bail!("lost track of the command");
                }
            }
            let stops = link.stops();
            for stop in stops.iter().skip(stops_seen) {
                let signal = match stop {
                    Stop::Signal(signal) => *signal,
                    Stop::Gone => libc::SIGTERM,
                };
                // Asked twice: don't wait any longer.
                let grace = if deadline.is_some() {
                    Duration::ZERO
                } else {
                    GRACE
                };
                deadline = Some(Instant::now() + grace);
                // SAFETY: no memory is involved. The group is the command's own.
                unsafe { libc::kill(-pid, signal) };
            }
            stops_seen = stops.len();
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                kill_all(self.id);
            }
            if checked.elapsed() > Duration::from_millis(500) && stopped_by_guard.is_none() {
                stopped_by_guard = guard()?;
                if stopped_by_guard.is_some() {
                    kill_all(self.id);
                }
                checked = Instant::now();
            }
        };

        ended.store(true, Ordering::Relaxed);
        for _ in 0..pumps {
            // A pump can hang on a connection that nobody reads from.
            while done.recv_timeout(Duration::from_millis(100)).is_err() {
                if link.stops().contains(&Stop::Gone) {
                    return Err(Stop::Gone.into());
                }
            }
        }
        Ok(match stopped_by_guard {
            Some(reason) => Outcome::Guard(reason),
            None => Outcome::Exit(exit),
        })
    }
}

/// Whether [`wait`] goes on, because the run still has processes.
static COLLECTING: AtomicBool = AtomicBool::new(false);

/// Whether this process may start others again. Before that, [`wait`] would
/// take their exit status away from whoever started them.
pub fn all_collected() -> bool {
    let start = Instant::now();
    while COLLECTING.load(Ordering::Relaxed) {
        if start.elapsed() > Duration::from_secs(1) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    true
}

/// Collect every child that ends, and report how `pid` did.
fn wait(pid: libc::pid_t) -> mpsc::Receiver<Exit> {
    let (tx, rx) = mpsc::channel();
    COLLECTING.store(true, Ordering::Relaxed);
    std::thread::spawn(move || {
        loop {
            let mut status = 0;
            // SAFETY: `status` is writable for the call.
            let ended = unsafe { libc::waitpid(-1, &raw mut status, 0) };
            if ended == pid {
                let _ = tx.send(if libc::WIFSIGNALED(status) {
                    Exit::Signal(libc::WTERMSIG(status))
                } else {
                    Exit::Code(libc::WEXITSTATUS(status))
                });
            }
            if ended < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                COLLECTING.store(false, Ordering::Relaxed);
                return;
            }
        }
    });
    rx
}

/// Pass output on until it ends, the other side closes it, or the command has
/// ended and what is left belongs to background processes.
fn pump(link: &Link, stream: Option<Stream>, pipe: OwnedFd, ended: &AtomicBool) {
    let mut pipe = fs::File::from(pipe);
    let mut buffer = vec![0; CHUNK];
    // When the command ended, and how much of its output was left here then.
    let mut end: Option<(Instant, usize)> = None;
    loop {
        if stream.is_some_and(|s| link.is_closed(s)) {
            // Dropping the pipe tells the command, as it would locally.
            return;
        }
        if ended.load(Ordering::Relaxed) {
            let (since, left) = end.get_or_insert_with(|| (Instant::now(), waiting_in(&pipe)));
            if *left == 0 && since.elapsed() > DRAIN {
                return;
            }
        }
        let mut poll = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `poll` is one valid entry, and the pipe is open.
        if unsafe { libc::poll(&raw mut poll, 1, 50) } <= 0 {
            continue;
        }
        match pipe.read(&mut buffer) {
            Ok(0) => return,
            Ok(n) => {
                if let Some((_, left)) = &mut end {
                    *left = left.saturating_sub(n);
                }
                let sent = match stream {
                    Some(stream) => link.sender.output(stream, &buffer[..n]),
                    None => link
                        .sender
                        .send(&entrepot_core::protocol::FromWorker::Progress(
                            buffer[..n].to_vec(),
                        )),
                };
                if sent.is_err() {
                    link.stop(Stop::Gone);
                    return;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// How many bytes a pipe holds.
fn waiting_in(pipe: &fs::File) -> usize {
    let mut bytes: libc::c_int = 0;
    // SAFETY: the pipe is open and `bytes` is writable for the call.
    unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &raw mut bytes) };
    usize::try_from(bytes).unwrap_or(0)
}

/// Remove what is left of a run.
pub fn clear(id: &str) {
    kill_all(id);
    process::forget(id);
    let _ = remove_all(&temp_dir(id));
}
