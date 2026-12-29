//! Running one command, and making sure that nothing of it outlives the run.

use crate::link::{Link, Stop};
use entrepot_core::protocol::{CHUNK, Exit, Stream};
use entrepot_snapshot::remove_all;
use jdx_err::Result;
use std::collections::{HashMap, HashSet};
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

/// In the environment of everything a run starts, to find it again.
pub const MARKER: &str = "ENTREPOT_JOB";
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

/// A directory for the command's temporary files. It has a short path because
/// Unix sockets are often made in it, and their paths are limited to 107 bytes.
pub fn temp_dir(id: &str) -> PathBuf {
    std::env::temp_dir().join(format!("entrepot-{id}"))
}

/// Become the parent of processes whose own parent ends, so that [`processes`]
/// finds them.
pub fn adopt_orphans() {
    #[cfg(target_os = "linux")]
    // SAFETY: this only sets a flag of the current process.
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
    }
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
    ) -> Result<Outcome> {
        let mut child = match self.command().spawn() {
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
        let pipes = [
            (Stream::Stdout, child.stdout.take().map(OwnedFd::from)),
            (Stream::Stderr, child.stderr.take().map(OwnedFd::from)),
        ];
        for (stream, pipe) in pipes {
            let pipe = pipe.expect("output is piped");
            let (link, ended, done) = (Arc::clone(link), Arc::clone(&ended), done_tx.clone());
            std::thread::spawn(move || {
                pump(&link, stream, pipe, &ended);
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
        for _ in 0..2 {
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
fn pump(link: &Link, stream: Stream, pipe: OwnedFd, ended: &AtomicBool) {
    let mut pipe = fs::File::from(pipe);
    let mut buffer = vec![0; CHUNK];
    // When the command ended, and how much of its output was left here then.
    let mut end: Option<(Instant, usize)> = None;
    loop {
        if link.is_closed(stream) {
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
                if link.sender.output(stream, &buffer[..n]).is_err() {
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

/// Every process of a run: those with its marker, those in their sessions, and
/// all descendants, since programs may clear the environment.
pub fn processes(id: &str) -> Vec<libc::pid_t> {
    let own = std::process::id() as libc::pid_t;
    let marker = format!("{MARKER}={id}");
    let mut parents = HashMap::new();
    let mut sessions = HashMap::new();
    let mut found = HashSet::new();
    let entries = fs::read_dir("/proc").into_iter().flatten().flatten();
    let mut pids: Vec<libc::pid_t> = entries
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect();
    // The newest first. They may end, and start others, before all have been
    // looked at.
    pids.sort_unstable_by(|a, b| b.cmp(a));
    for pid in pids {
        let Some(stat) = stat(pid) else {
            continue;
        };
        if stat.dead() || pid == own {
            continue;
        }
        parents.insert(pid, stat.parent);
        sessions.insert(pid, stat.session);
        let environ = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        if environ.split(|b| *b == 0).any(|v| v == marker.as_bytes()) {
            found.insert(pid);
        }
    }
    let marked: HashSet<_> = found.iter().filter_map(|pid| sessions.get(pid)).collect();
    let in_sessions: Vec<_> = sessions
        .iter()
        .filter(|(_, session)| marked.contains(session))
        .map(|(pid, _)| *pid)
        .collect();
    found.extend(in_sessions);
    loop {
        let more: Vec<_> = parents
            .iter()
            .filter(|(pid, parent)| {
                !found.contains(pid) && (**parent == own || found.contains(parent))
            })
            .map(|(pid, _)| *pid)
            .collect();
        if more.is_empty() {
            return found.into_iter().collect();
        }
        found.extend(more);
    }
}

/// From `/proc/<pid>/stat`.
struct ProcessStat {
    state: char,
    parent: libc::pid_t,
    session: libc::pid_t,
    /// With the number, this tells a process from a later one that has the same
    /// number.
    started: u64,
}

impl ProcessStat {
    /// Whether it runs none of its own code any more, after a `SIGSTOP`.
    fn halted(&self) -> bool {
        // `D` waits in the kernel, and stops before it gets back out of it.
        matches!(self.state, 'T' | 't' | 'D') || self.dead()
    }

    fn dead(&self) -> bool {
        matches!(self.state, 'Z' | 'X')
    }
}

fn stat(pid: libc::pid_t) -> Option<ProcessStat> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name before it is in parentheses and can contain anything.
    let mut fields = stat[stat.rfind(')')? + 1..].split_whitespace();
    Some(ProcessStat {
        state: fields.next()?.chars().next()?,
        parent: fields.next()?.parse().ok()?,
        session: fields.nth(1)?.parse().ok()?,
        started: fields.nth(15)?.parse().ok()?,
    })
}

/// Kill all of a run's processes, including any they start meanwhile. Gives up
/// on one that the kernel can't end, such as one waiting for a broken disk.
pub fn kill_all(id: &str) {
    // SAFETY: no memory is involved.
    let send = |pid, signal| unsafe { libc::kill(pid, signal) };
    let start = Instant::now();
    // Those that were told to stop, with their start. One of them can have
    // started another program since it was found, so that nothing tells any more
    // that it belongs to the run.
    let mut told = HashMap::new();
    let (mut any, mut empty) = (false, 0);
    while start.elapsed() < Duration::from_secs(5) {
        // Stop all of them first. Else a shell whose program is killed before it
        // would go on with the next line of its script.
        let mut running = false;
        let found = processes(id);
        for &pid in &found {
            if let Some(stat) = stat(pid)
                && told.insert(pid, stat.started) != Some(stat.started)
            {
                send(pid, libc::SIGSTOP);
                running = true;
            }
        }
        told.retain(|pid, started| {
            let now = stat(*pid).filter(|now| now.started == *started && !now.dead());
            running |= now.as_ref().is_some_and(|now| !now.halted());
            now.is_some()
        });
        if told.is_empty() && found.is_empty() {
            // One look can miss a process that is just starting another program,
            // or that ended after it had started the next one. So where there
            // were some, it takes several.
            empty += 1;
            if !any || empty == 4 {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        (any, empty) = (true, 0);
        if running && start.elapsed() < Duration::from_secs(1) {
            // It takes a moment, and they may have started others before that.
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        for (pid, started) in &told {
            // Its number may have gone to another process meanwhile.
            if stat(*pid).is_some_and(|now| now.started == *started) {
                send(*pid, libc::SIGKILL);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Remove what is left of a run.
pub fn clear(id: &str) {
    kill_all(id);
    let _ = remove_all(&temp_dir(id));
}
