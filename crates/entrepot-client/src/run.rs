//! One run, from this side.

use crate::config::Worker;
use crate::ssh::{self, Connection, Errors, OnStall};
use crate::{FAILED, environment, identity};
use entrepot_core::protocol::{
    CHUNK, Cleaned, Command, Frame, FromWorker, HEARTBEAT, Listener, Request, RunRequest, Sender,
    Silence, Stream, ToWorker, receive,
};
use entrepot_core::size::Size;
use entrepot_core::{Hash, Kind, RelPath};
use entrepot_snapshot::git::Repo;
use entrepot_snapshot::{Options, Snapshot, take, take::open};
use jdx_err::{Context as _, Result, bail, ensure};
use signal_hook::iterator::Signals;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write as _};
use std::os::fd::{AsFd as _, AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Default)]
pub struct RunOptions {
    pub command: Vec<OsString>,
    /// `NAME` or `NAME=VALUE`.
    pub env: Vec<String>,
    /// Ignored files to send, relative to the current directory.
    pub include: Vec<PathBuf>,
    pub fresh: bool,
    pub quiet: bool,
    pub verbose: bool,
    /// Give up if the command can't start within this time.
    pub max_wait: Option<Duration>,
}

/// What [`set_not_started`] chose, or 0.
static NOT_STARTED: AtomicI32 = AtomicI32::new(0);

/// The worker has had all it needs to start the command. From then on only the
/// worker can say that it didn't.
static MAY_HAVE_STARTED: AtomicBool = AtomicBool::new(false);

/// Choose the exit code for a failure of entrepot after which the command
/// certainly didn't start.
pub fn set_not_started(code: u8) -> Result<()> {
    ensure!(code != 0, "`--not-started 0` would look like success");
    NOT_STARTED.store(code.into(), Ordering::SeqCst);
    Ok(())
}

/// From now on, a failure doesn't mean that nothing happened.
pub(crate) fn may_have_started() {
    MAY_HAVE_STARTED.store(true, Ordering::SeqCst);
}

/// The exit code to end with when entrepot itself failed.
pub fn failure_code() -> i32 {
    match NOT_STARTED.load(Ordering::SeqCst) {
        0 => FAILED,
        _ if MAY_HAVE_STARTED.load(Ordering::SeqCst) => FAILED,
        code => code,
    }
}

/// A worker can't run the command, which didn't start. Another one may.
#[derive(Debug)]
pub struct Unsuitable(String);

impl std::fmt::Display for Unsuitable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for Unsuitable {}

/// How often to start over when files change while they are being sent.
const ATTEMPTS: u32 = 5;

/// Run a command on the worker. Returns the exit code to end with. An error
/// means that entrepot failed and the command has no result.
pub fn run(worker: &Worker, options: &RunOptions) -> Result<i32> {
    run_or(worker, options, OnStall::Exit)
}

/// Like [`run`]. `on_stall` is for a worker that doesn't get ready; when it stops
/// answering later, the command may have started.
pub(crate) fn run_or(worker: &Worker, options: &RunOptions, on_stall: OnStall) -> Result<i32> {
    ensure!(!options.command.is_empty(), "there is no command to run");
    let dir = std::env::current_dir().wrap_err("could not find the current directory")?;
    for attempt in 1.. {
        let path = match attempt_run(worker, options, &dir, on_stall)? {
            Attempt::Done(code) => return Ok(code),
            Attempt::Changed(path) => path,
        };
        if let Some(code) = interrupted() {
            return Ok(code);
        }
        ensure!(
            attempt < ATTEMPTS,
            "`{path}` keeps changing while the worktree is being sent"
        );
    }
    unreachable!()
}

/// The signal that asked us to stop, or 0. An attempt that ends for another
/// reason must not hide it from the next.
static INTERRUPT: LazyLock<Arc<AtomicUsize>> = LazyLock::new(Arc::default);

/// The exit code to end with, if we were asked to stop.
fn interrupted() -> Option<i32> {
    match INTERRUPT.load(Ordering::SeqCst) {
        0 => None,
        signal => Some(128 + signal as i32),
    }
}

/// When the last signal arrived.
static INTERRUPTED_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Like [`interrupted`], for when the connection has just closed. Whoever stops
/// a whole tree of processes may get to `ssh` a moment before they get to us. A
/// signal from longer ago isn't why it closed.
fn interrupted_just_now(closed: Option<Instant>) -> Option<i32> {
    let now = Instant::now();
    let closed = closed.unwrap_or(now);
    loop {
        let at = *INTERRUPTED_AT.lock().unwrap_or_else(|e| e.into_inner());
        if at.is_some_and(|at| closed.saturating_duration_since(at) < Duration::from_secs(1)) {
            return interrupted();
        }
        if now.elapsed() > Duration::from_millis(500) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

enum Attempt {
    Done(i32),
    /// This file changed after the snapshot was taken and before it was sent.
    Changed(String),
}

pub(crate) fn cache_dir() -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_CACHE_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".cache")))?;
    Some(dir.join("entrepot/worktrees"))
}

/// Delete what is known about worktrees that nobody used for a month. Most of
/// them are gone by then, and the rest only loses some time.
fn forget_old(dir: &Path) {
    const MONTH: Duration = Duration::from_secs(30 * 24 * 3600);
    for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let changed = file.metadata().and_then(|meta| meta.modified()).ok();
        let age = changed.and_then(|time| time.elapsed().ok());
        if age.is_some_and(|age| age > MONTH) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

fn attempt_run(
    worker: &Worker,
    options: &RunOptions,
    dir: &Path,
    on_stall: OnStall,
) -> Result<Attempt> {
    let begin = Instant::now();
    let mut progress = crate::progress::Run::new(options.quiet);
    let repo = Repo::find(dir)?;
    let worktree = identity::worktree(&repo.git_dir);
    let cache = cache_dir().map(|dir| dir.join(&worktree));
    let cwd = dir
        .strip_prefix(&repo.root)
        .wrap_err("the current directory is not in the worktree")?;
    let snapshot_options = Options {
        include: options
            .include
            .iter()
            .map(|path| clean_path(&cwd.join(path)))
            .collect::<Result<_>>()?,
        cache: cache.clone(),
    };
    // Signing in takes a while, so don't wait until the snapshot is done. That
    // can take long as well, and the session shows the worker that we are here.
    let (snapshot, session) = std::thread::scope(|scope| {
        let session = scope.spawn(|| Session::open(worker, options, on_stall, OnStall::Exit));
        let snapshot = take(dir, &snapshot_options);
        (snapshot, session.join().expect("connecting panicked"))
    });
    let snapshot = snapshot?;
    progress.snapshot(&snapshot.manifest);
    let session = session?;
    if let Some(dir) = cache_dir() {
        forget_old(&dir);
    }
    let left_out = LeftOut::new(&snapshot, cache.as_deref());
    if !options.quiet {
        left_out.tell_if_new();
    }

    let project = identity::project(&repo);
    let request = RunRequest {
        worktree,
        live_worktrees: repo
            .worktrees()
            .iter()
            .map(|dir| identity::worktree(dir))
            .collect(),
        manifest: snapshot.manifest.clone(),
        git: snapshot.git.clone(),
        command: Command {
            argv: options
                .command
                .iter()
                .map(|word| word.clone().into_vec())
                .collect(),
            cwd: (!cwd.as_os_str().is_empty())
                .then(|| RelPath::new(cwd.as_os_str().as_bytes()))
                .transpose()?,
            env: environment::select(std::env::vars_os(), &options.env)?,
            umask: umask(),
            open_files: open_files(),
        },
        project,
        fresh: options.fresh,
        progress: progress.attached(),
        max_wait: options.max_wait,
    };
    let ready = begin.elapsed();
    session.forward_signals()?;
    // During an attempt that isn't the first.
    if let Some(code) = interrupted() {
        progress.cancel();
        return Ok(Attempt::Done(code));
    }
    session.send(&ToWorker::Request(Request::Run(Box::new(request))))?;
    progress.phase("preparing", 0, 0);
    let code = match session.converse_with(Some(&snapshot), Some(&mut progress))? {
        Answer::Exit(code) => {
            progress.finish(code);
            code
        }
        Answer::Interrupted(code) => {
            progress.cancel();
            return Ok(Attempt::Done(code));
        }
        Answer::Changed(path) => {
            progress.cancel();
            return Ok(Attempt::Changed(path));
        }
        Answer::Cleaned(_) | Answer::Queue(_) | Answer::Granted => {
            bail!("the worker answered another question")
        }
    };
    if options.verbose {
        say(&format!(
            "entrepot: snapshot and connection {:.2}s, total {:.2}s",
            ready.as_secs_f64(),
            begin.elapsed().as_secs_f64()
        ));
    }
    if code != 0 && code < 128 && !options.quiet {
        left_out.tell();
    }
    if code == FAILED {
        // Even when quiet: nothing else tells it from a failure of entrepot.
        say(&format!(
            "entrepot: the command itself ended with exit code {FAILED}"
        ));
    }
    Ok(Attempt::Done(code))
}

/// Delete this worktree's copy on the worker, or those of all the project's
/// worktrees.
pub fn clean(worker: &Worker, all: bool) -> Result<()> {
    let repo = Repo::find(&std::env::current_dir()?)?;
    let project = identity::project(&repo);
    let options = RunOptions::default();
    let session = Session::open(worker, &options, OnStall::Exit, OnStall::Exit)?;
    session.send(&ToWorker::Request(Request::Clean {
        project: project.clone(),
        worktree: (!all).then(|| identity::worktree(&repo.git_dir)),
    }))?;
    let Answer::Cleaned(cleaned) = session.converse(None)? else {
        bail!("the worker answered another question");
    };
    let text = if all {
        cleaned_all(&cleaned, &project.name, &worker.name)
    } else {
        cleaned_one(&cleaned, &repo.root, &worker.name)
    };
    write(Stream::Stdout, text.as_bytes())?;
    Ok(())
}

fn count_copies(n: u32) -> String {
    format!("{n} {}", if n == 1 { "copy" } else { "copies" })
}

fn cleaned_all(cleaned: &Cleaned, project: &str, worker: &str) -> String {
    let mut text = format!(
        "deleted {} of {project} on {worker} ({})\n",
        count_copies(cleaned.copies),
        Size(cleaned.bytes)
    );
    if cleaned.in_use > 0 {
        text += &format!("kept {} in use\n", count_copies(cleaned.in_use));
    }
    text
}

fn cleaned_one(cleaned: &Cleaned, worktree: &Path, worker: &str) -> String {
    let worktree = worktree.display();
    let size = Size(cleaned.bytes);
    let mut text = if cleaned.copies > 0 {
        format!("deleted the copy of {worktree} on {worker} ({size})\n")
    } else if cleaned.in_use > 0 {
        format!("kept the copy of {worktree} on {worker}, because it is in use\n")
    } else if cleaned.bytes > 0 {
        format!(
            "there is no copy of {worktree} on {worker}; deleted what earlier copies of the project shared ({size})\n"
        )
    } else {
        format!("there is no copy of {worktree} on {worker}\n")
    };
    if cleaned.others > 0 {
        let (remain, them) = if cleaned.others == 1 {
            ("remains", "it")
        } else {
            ("remain", "them")
        };
        text += &format!(
            "{} of other worktrees {remain}; `--all` deletes {them} too\n",
            count_copies(cleaned.others)
        );
    }
    text
}

/// How many runs are going on or waiting on the worker.
pub(crate) fn queue_length(worker: &Worker) -> Result<u32> {
    let options = RunOptions::default();
    // Others are asked at the same time, and they can take the run.
    let session = Session::open(worker, &options, OnStall::Fail, OnStall::Fail)?;
    session.send(&ToWorker::Request(Request::Queue))?;
    let Answer::Queue(length) = session.converse(None)? else {
        bail!("the worker answered another question");
    };
    Ok(length)
}

/// Resolve `.` and `..` without looking at the filesystem.
fn clean_path(path: &Path) -> Result<PathBuf> {
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::Normal(name) => clean.push(name),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir if clean.pop() => {}
            _ => bail!("--include {}: it isn't in the worktree", path.display()),
        }
    }
    ensure!(
        !clean.as_os_str().is_empty(),
        "--include needs a file or directory below the worktree's root"
    );
    Ok(clean)
}

fn umask() -> u32 {
    // SAFETY: no memory is involved. There is no way to read it without setting
    // it, and no other thread creates files at this point.
    unsafe {
        let mask = libc::umask(0o022);
        libc::umask(mask);
        #[allow(clippy::unnecessary_cast)] // u16 on some systems
        {
            mask as u32
        }
    }
}

fn open_files() -> u64 {
    // SAFETY: an all-zero `rlimit` is a valid value of that plain C struct.
    let mut limit: libc::rlimit = unsafe { std::mem::zeroed() };
    // SAFETY: `limit` is writable for the call.
    match unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } {
        0 => limit.rlim_cur,
        _ => 1024,
    }
}

/// What the worker doesn't get. A person has to know when that matters: the
/// first time, when it changes, and when a command fails.
struct LeftOut {
    message: Option<String>,
    told: Option<PathBuf>,
}

impl LeftOut {
    fn new(snapshot: &Snapshot, cache: Option<&Path>) -> Self {
        const SHOWN: usize = 8;
        // Everyone knows that build output stays behind.
        let names: Vec<_> = snapshot
            .left_out
            .iter()
            .filter(|path| {
                let full = snapshot.repo.root.join(path);
                let name = full.file_name().unwrap_or_default();
                // Can be a link to a place that only a build makes.
                let target = name == "target" && full.with_file_name("Cargo.toml").exists();
                !(target || name == "node_modules" || full.join("CACHEDIR.TAG").exists())
            })
            .cloned()
            .collect();
        let message = (!names.is_empty()).then(|| {
            let more = match names.len().saturating_sub(SHOWN) {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            format!(
                "entrepot: ignored by Git and not sent (use --include if the command needs them): {}{more}",
                names[..names.len().min(SHOWN)].join(", ")
            )
        });
        Self {
            message,
            told: cache.map(|path| path.with_extension("left-out")),
        }
    }

    fn tell(&self) {
        if let Some(message) = &self.message {
            say(message);
        }
    }

    fn tell_if_new(&self) {
        let message = self.message.clone().unwrap_or_default();
        let Some(file) = &self.told else {
            return self.tell();
        };
        if std::fs::read_to_string(file).unwrap_or_default() != message {
            self.tell();
            let _ = std::fs::write(file, message);
        }
    }
}

enum Answer {
    Exit(i32),
    Interrupted(i32),
    Changed(String),
    Cleaned(Cleaned),
    Queue(u32),
    Granted,
}

/// State that the threads of a session share.
struct Shared {
    sender: Sender<ChildStdin>,
    silence: Silence,
    /// The worker sent the command's result, or we no longer want one.
    over: AtomicBool,
    /// When the connection closed. We may read that much later, because nothing
    /// is read while whoever takes our output is slow.
    closed: Mutex<Option<Instant>>,
}

/// Wait until nobody can write to `pipe` any more, whether or not everything in
/// it has been read. False if that can't be found out.
#[cfg(not(target_os = "macos"))]
fn wait_until_closed(pipe: &OwnedFd) -> bool {
    let mut poll = libc::pollfd {
        fd: pipe.as_raw_fd(),
        events: 0,
        revents: 0,
    };
    loop {
        // SAFETY: `poll` is one valid entry.
        if unsafe { libc::poll(&mut poll, 1, -1) } >= 0 {
            return true;
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return false;
        }
    }
}

/// Wait until nobody can write to `pipe` any more, whether or not everything in
/// it has been read. False if that can't be found out. Here `poll` doesn't tell
/// while there is something to read.
#[cfg(target_os = "macos")]
fn wait_until_closed(pipe: &OwnedFd) -> bool {
    // SAFETY: no memory is involved, and the result is checked.
    let queue = match unsafe { libc::kqueue() } {
        -1 => return false,
        // SAFETY: it was just opened, and nothing else has it.
        fd => unsafe { OwnedFd::from_raw_fd(fd) },
    };
    // SAFETY: an all-zero `kevent` is a valid value of that plain C struct.
    let mut event: libc::kevent = unsafe { std::mem::zeroed() };
    event.ident = pipe.as_raw_fd() as usize;
    event.filter = libc::EVFILT_READ;
    // Tell once for each change, not again and again for what is still unread.
    event.flags = libc::EV_ADD | libc::EV_CLEAR;
    let mut changes = 1;
    loop {
        let change = event;
        // SAFETY: `change` and `event` are one valid entry each, and there is
        // no timeout.
        let count = unsafe {
            libc::kevent(
                queue.as_raw_fd(),
                &raw const change,
                changes,
                &raw mut event,
                1,
                std::ptr::null(),
            )
        };
        if count > 0 {
            if event.flags & libc::EV_ERROR != 0 {
                return false;
            }
            if event.flags & libc::EV_EOF != 0 {
                return true;
            }
            changes = 0;
        } else if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return false;
        }
    }
}

pub(crate) struct Session<'a> {
    worker: &'a Worker,
    options: &'a RunOptions,
    child: Child,
    frames: Receiver<Result<Option<Frame<FromWorker>>>>,
    errors: Errors,
    shared: Arc<Shared>,
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        self.shared.over.store(true, Ordering::Relaxed);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl<'a> Session<'a> {
    /// What to do when the worker stops answering depends on whether that is
    /// before it is ready or `later`.
    pub(crate) fn open(
        worker: &'a Worker,
        options: &'a RunOptions,
        at_first: OnStall,
        later: OnStall,
    ) -> Result<Self> {
        let connection = ssh::connect(worker, at_first)?;
        Ok(Self::new(worker, connection, options, later))
    }

    /// Returns when nothing else runs in this session's slot of the worker. It
    /// is given back when the session ends.
    pub(crate) fn wait_for_slot(&self, first: bool, max_wait: Option<Duration>) -> Result<()> {
        let request = Request::Hold { first, max_wait };
        self.send(&ToWorker::Request(request))?;
        let Answer::Granted = self.converse(None)? else {
            bail!("the worker answered another question");
        };
        // Losing the connection is no reason to end this process any more.
        self.shared.over.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub(crate) fn is_closed(&self) -> bool {
        let closed = self.shared.closed.lock();
        closed.unwrap_or_else(|e| e.into_inner()).is_some()
    }

    fn new(
        worker: &'a Worker,
        connection: Connection,
        options: &'a RunOptions,
        on_stall: OnStall,
    ) -> Self {
        let shared = Arc::new(Shared {
            sender: Sender::new(connection.stdin),
            silence: Silence::default(),
            over: AtomicBool::new(false),
            closed: Mutex::new(None),
        });
        if let Ok(pipe) = connection.stdout.get_ref().as_fd().try_clone_to_owned() {
            let watch = Arc::clone(&shared);
            std::thread::spawn(move || {
                if wait_until_closed(&pipe) {
                    *watch.closed.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                }
            });
        }
        let beat = Arc::clone(&shared);
        std::thread::spawn(move || {
            while beat.sender.send(&ToWorker::Ping).is_ok() {
                std::thread::sleep(HEARTBEAT);
            }
        });
        let mut input = Listener {
            reader: connection.stdout,
            silence: shared.silence.clone(),
        };
        let reader = Arc::clone(&shared);
        // Bounded, so that whoever reads our output slows the command down.
        let (tx, frames) = mpsc::sync_channel(8);
        let stalled = tx.clone();
        // A thread of its own also listens while we send. Otherwise a worker that
        // takes nothing and says nothing would be waited for forever.
        std::thread::spawn(move || {
            loop {
                let frame = receive(&mut input);
                if matches!(frame, Ok(Some(Frame::Message(FromWorker::Ping)))) {
                    // Nobody takes frames while a snapshot is taken or sent, and
                    // then these would fill the channel and end the listening.
                    continue;
                }
                let last = !matches!(frame, Ok(Some(_)));
                if matches!(frame, Ok(Some(Frame::Message(FromWorker::Exit(_))))) {
                    reader.over.store(true, Ordering::Relaxed);
                }
                if tx.send(frame).is_err() || last {
                    break;
                }
            }
        });
        let watch = Arc::clone(&shared);
        let name = worker.name.clone();
        std::thread::spawn(move || {
            while !watch.over.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(1));
                if watch.silence.is_too_long() && !watch.over.load(Ordering::Relaxed) {
                    if on_stall == OnStall::Fail {
                        let error = jdx_err::err!("worker `{name}` stopped answering");
                        let _ = stalled.send(Err(error));
                        return;
                    }
                    // The main thread may be stuck sending, so end it all here.
                    say(&format!(
                        "entrepot: error: worker `{name}` stopped answering, so the command has no result"
                    ));
                    std::process::exit(failure_code());
                }
            }
        });
        Self {
            worker,
            options,
            child: connection.child,
            frames,
            errors: connection.errors,
            shared,
        }
    }

    fn lost(&self) -> jdx_err::Report {
        jdx_err::err!(
            "lost the connection to worker `{}`, so the command has no result{}",
            self.worker.name,
            self.errors.tail()
        )
    }

    /// A closed connection isn't an error here: the worker may have said why
    /// before it closed, and [`Session::converse`] reads that.
    fn send(&self, message: &ToWorker) -> Result<()> {
        still_open(self.shared.sender.send(message)).map(|_| ())
    }

    /// Pass signals on instead of ending. The worker stops the command and
    /// reports how it ended.
    fn forward_signals(&self) -> Result<()> {
        // `nohup` and shells that start background jobs ignore some of them, and
        // that has to stay so.
        let wanted = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];
        let wanted: Vec<_> = wanted.into_iter().filter(|s| !is_ignored(*s)).collect();
        for signal in &wanted {
            signal_hook::flag::register_usize(*signal, Arc::clone(&INTERRUPT), *signal as usize)?;
        }
        let mut signals = Signals::new(wanted)?;
        let shared = Arc::clone(&self.shared);
        std::thread::spawn(move || {
            for (count, signal) in signals.forever().enumerate() {
                *INTERRUPTED_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
                let code = 128 + signal;
                if count >= 2 {
                    std::process::exit(code);
                }
                // In case the connection is stuck. The worker notices that we
                // are gone and stops the command.
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(if count == 0 { 8 } else { 1 }));
                    std::process::exit(code);
                });
                let shared = Arc::clone(&shared);
                std::thread::spawn(move || shared.sender.send(&ToWorker::Signal(signal)));
            }
        });
        Ok(())
    }

    /// None if the connection closed.
    fn next(&self) -> Result<Option<Frame<FromWorker>>> {
        match self.frames.recv() {
            Ok(Ok(Some(frame))) => Ok(Some(frame)),
            Ok(Err(e)) if !e.is::<io::Error>() => Err(e),
            Ok(Ok(None) | Err(_)) | Err(_) => Ok(None),
        }
    }

    fn note(&self, message: &str) {
        if !self.options.quiet {
            say(&format!("entrepot: {message}"));
        }
    }

    fn converse(&self, snapshot: Option<&Snapshot>) -> Result<Answer> {
        self.converse_with(snapshot, None)
    }
    fn converse_with(
        &self,
        snapshot: Option<&Snapshot>,
        mut progress: Option<&mut crate::progress::Run>,
    ) -> Result<Answer> {
        let mut closed = [false; 2];
        let mut started = false;
        loop {
            let Some(frame) = self.next()? else {
                let closed = *self.shared.closed.lock().unwrap_or_else(|e| e.into_inner());
                return match interrupted_just_now(closed) {
                    Some(code) => Ok(Answer::Interrupted(code)),
                    None => Err(self.lost()),
                };
            };
            match frame {
                Frame::Output(stream, data) => {
                    let closed = &mut closed[stream as usize];
                    if *closed {
                        continue;
                    }
                    match write(stream, &data) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {
                            *closed = true;
                            self.send(&ToWorker::CloseOutput(stream))?;
                        }
                        Err(e) => return Err(e).wrap_err("could not write the command's output"),
                    }
                }
                Frame::Data(_) => bail!("the worker sent something unexpected"),
                Frame::Message(message) => match message {
                    FromWorker::Ping | FromWorker::Stored => {}
                    FromWorker::Need { files, tips, have } => {
                        let snapshot = snapshot.expect("only a run needs files");
                        if let Some(path) = self.upload(snapshot, &files, &tips, &have)? {
                            return Ok(Answer::Changed(path));
                        }
                    }
                    FromWorker::WaitEnded => {
                        if let Some(p) = progress.as_deref_mut() {
                            p.phase("preparing", 0, 0);
                        }
                    }
                    FromWorker::Progress(bytes) => {
                        if started && let Some(p) = progress.as_deref_mut() {
                            p.feed(&bytes);
                        }
                    }
                    FromWorker::Status(message) => {
                        if let Some(p) = progress.as_deref_mut() {
                            p.status(&message);
                        }
                        self.note(&message);
                    }
                    FromWorker::Started(how) => {
                        started = true;
                        if let Some(p) = progress.as_deref_mut() {
                            p.started(&how);
                        }
                        if self.options.verbose {
                            self.note(&format!(
                                "running on {} in {} copy: waited {:.2}s, prepared in {:.2}s ({} written, {} deleted)",
                                self.worker.name,
                                if how.new_copy { "a new" } else { "its" },
                                how.waited.as_secs_f64(),
                                how.prepared.as_secs_f64(),
                                how.written,
                                how.deleted,
                            ));
                        }
                    }
                    FromWorker::Exit(exit) => return Ok(Answer::Exit(exit.code())),
                    FromWorker::Failed(message) => {
                        // It says so before it starts the command.
                        MAY_HAVE_STARTED.store(started, Ordering::SeqCst);
                        bail!("on worker `{}`: {message}", self.worker.name)
                    }
                    FromWorker::NotStarted(message) => {
                        MAY_HAVE_STARTED.store(false, Ordering::SeqCst);
                        bail!("on worker `{}`: {message}", self.worker.name)
                    }
                    FromWorker::Unsuitable(message) => {
                        MAY_HAVE_STARTED.store(false, Ordering::SeqCst);
                        let message = format!("on worker `{}`: {message}", self.worker.name);
                        return Err(Unsuitable(message).into());
                    }
                    FromWorker::Granted => return Ok(Answer::Granted),
                    FromWorker::Queue(length) => return Ok(Answer::Queue(length)),
                    FromWorker::Cleaned(cleaned) => return Ok(Answer::Cleaned(cleaned)),
                },
            }
        }
    }

    /// Send what the worker doesn't have. Returns the path of a file that no
    /// longer is what the snapshot says.
    fn upload(
        &self,
        snapshot: &Snapshot,
        files: &[u32],
        tips: &[String],
        have: &[String],
    ) -> Result<Option<String>> {
        let entries = files.iter().map(|i| {
            let entry = snapshot.manifest.entries().get(*i as usize);
            entry.ok_or_else(|| jdx_err::err!("the worker asked for a file that isn't there"))
        });
        let entries = entries.collect::<Result<Vec<_>>>()?;
        let bytes: u64 = entries
            .iter()
            .map(|entry| match entry.kind {
                Kind::File { size, .. } => size,
                _ => 0,
            })
            .sum();
        if self.options.verbose || bytes > 100 << 20 {
            self.note(&format!("sending {} files ({})", files.len(), Size(bytes)));
        }
        for entry in entries {
            let Kind::File { hash, size, .. } = &entry.kind else {
                bail!("the worker asked for something that isn't a file");
            };
            if !self.upload_file(snapshot, &entry.path, *hash, *size)? {
                return Ok(Some(entry.path.to_string()));
            }
        }
        if !tips.is_empty() {
            if have.is_empty() {
                self.note(&format!(
                    "first run of this project on {}: sending its Git history",
                    self.worker.name
                ));
            }
            self.upload_pack(snapshot, tips, have)?;
        }
        MAY_HAVE_STARTED.store(true, Ordering::SeqCst);
        if !still_open(self.shared.sender.send(&ToWorker::Sent))? {
            // The worker never got it, so it is still waiting for it.
            MAY_HAVE_STARTED.store(false, Ordering::SeqCst);
        }
        Ok(None)
    }

    fn upload_file(
        &self,
        snapshot: &Snapshot,
        path: &RelPath,
        hash: Hash,
        size: u64,
    ) -> Result<bool> {
        let Some(file) = open(&snapshot.repo.root, path, size)
            .wrap_err_with(|| format!("could not read `{path}`"))?
        else {
            return Ok(false);
        };
        self.send(&ToWorker::Blob { hash, size })?;
        let mut hasher = blake3::Hasher::new();
        let mut file = file.take(size);
        let mut buffer = vec![0; CHUNK];
        let mut sent = 0;
        while let n @ 1.. = file.read(&mut buffer)? {
            hasher.update(&buffer[..n]);
            sent += n as u64;
            if !still_open(self.shared.sender.data(&buffer[..n]))? {
                return Ok(true);
            }
        }
        Ok(sent == size && hasher.finalize().as_bytes() == &hash.0)
    }

    fn upload_pack(&self, snapshot: &Snapshot, tips: &[String], have: &[String]) -> Result<()> {
        self.send(&ToWorker::Pack)?;
        let mut child = snapshot.repo.pack(tips, have)?;
        let mut pack = child.stdout.take().expect("stdout is piped");
        let mut buffer = vec![0; CHUNK];
        while let n @ 1.. = pack.read(&mut buffer)? {
            if !still_open(self.shared.sender.data(&buffer[..n]))? {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(());
            }
        }
        let out = child.wait_with_output()?;
        ensure!(
            out.status.success(),
            "could not read the Git history: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        self.send(&ToWorker::PackEnd)
    }
}

/// Whether the connection could still be written to.
fn still_open(result: io::Result<()>) -> Result<bool> {
    match result {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(e) => Err(e).wrap_err("could not send to the worker"),
    }
}

/// Print a line for the person who waits. That nobody reads it is no reason to
/// fail, and even less to panic as `eprintln!` does.
pub fn say(line: &str) {
    let _ = write(Stream::Stderr, format!("{line}\n").as_bytes());
}

/// Write all of `data`, also to a pipe that doesn't wait for its reader. Whoever
/// started us may have made it so.
fn write(stream: Stream, mut data: &[u8]) -> io::Result<()> {
    let fd = match stream {
        Stream::Stdout => 1,
        Stream::Stderr => 2,
    };
    // SAFETY: the file is never closed here, so the descriptor stays open.
    let out = std::mem::ManuallyDrop::new(unsafe { File::from_raw_fd(fd) });
    while !data.is_empty() {
        match (&*out).write(data) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let mut poll = libc::pollfd {
                    fd,
                    events: libc::POLLOUT,
                    revents: 0,
                };
                // SAFETY: `poll` is one valid entry.
                unsafe { libc::poll(&raw mut poll, 1, -1) };
            }
            // Closed from the start, so nobody wants it.
            Err(e) if e.raw_os_error() == Some(libc::EBADF) => return Ok(()),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub(crate) fn is_ignored(signal: libc::c_int) -> bool {
    // SAFETY: an all-zero `sigaction` is a valid value of that plain C struct,
    // and passing no new action only reads the current one.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        libc::sigaction(signal, std::ptr::null(), &raw mut action) == 0
            && action.sa_sigaction == libc::SIG_IGN
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn included_paths_stay_in_the_worktree() {
        let clean = |path: &str| clean_path(Path::new(path)).ok();
        assert_eq!(clean("a/./b/../c"), Some("a/c".into()));
        assert_eq!(clean("a/../.."), None);
        assert_eq!(clean("/etc"), None);
        assert_eq!(clean("a/.."), None);
    }
}
