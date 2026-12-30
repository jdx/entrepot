//! Running a command here while it holds a slot of a worker, for work that uses
//! that machine without entrepot.

use crate::FAILED;
use crate::config::Worker;
use crate::run::{RunOptions, Session, is_ignored, may_have_started, say};
use crate::ssh::OnStall;
use entrepot_core::protocol::Exit;
use jdx_err::{OptionExt as _, Result, ensure};
use signal_hook::iterator::Signals;
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

#[derive(Debug, Default)]
pub struct HoldOptions {
    pub command: Vec<OsString>,
    /// Go before all that are waiting, except others like this.
    pub first: bool,
    /// Give up if there is no slot within this time.
    pub max_wait: Option<Duration>,
}

/// Wait for a slot of the worker and run a command here. Returns the exit code
/// to end with. An error means that the command was not started.
pub fn hold(worker: &Worker, options: &HoldOptions) -> Result<i32> {
    let (program, args) = options
        .command
        .split_first()
        .wrap_err("there is no command to run")?;
    // If whoever started this ignores it, nobody can ask how a command ended.
    // SAFETY: no handler is involved.
    unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };
    let running = Arc::new(Mutex::new(None));
    let wanted = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];
    let mut signals = Signals::new(wanted.into_iter().filter(|s| !is_ignored(*s)))?;
    let handle = signals.handle();
    let command = Arc::clone(&running);
    let passing = std::thread::spawn(move || {
        for signal in signals.forever() {
            // Kept, so that the command can't start meanwhile.
            let command = lock(&command);
            let Some(pid) = *command else {
                std::process::exit(128 + signal);
            };
            // A terminal sends these to the command as well. On macOS nothing
            // tells whether it was the terminal, and to many programs a second
            // one means that they shouldn't clean up. So one that was sent only
            // to this process gets lost if a terminal is there. A hangup is always
            // passed on: when the terminal is gone, nothing tells that it was
            // there, and without one the command would keep the slot.
            let twice = matches!(signal, libc::SIGINT | libc::SIGQUIT) && has_terminal();
            if !twice {
                // SAFETY: no memory is involved. The command is only collected
                // after this thread has ended, so nothing else has its number.
                unsafe { libc::kill(pid, signal) };
            }
        }
    });

    let quiet = RunOptions::default();
    let session = Session::open(worker, &quiet, OnStall::Exit, OnStall::Exit)
        .inspect_err(|_| give_signals_time())?;
    session
        .wait_for_slot(options.first, options.max_wait)
        .inspect_err(|_| {
            if session.is_closed() {
                give_signals_time();
            }
        })?;

    // From here on this process has to stay, because the slot goes with it.
    let mut pid_of_command = lock(&running);
    let mut child = match Command::new(program).args(args).spawn() {
        Ok(child) => child,
        Err(e) => {
            say(&format!(
                "entrepot: could not start `{}`: {e}",
                program.to_string_lossy()
            ));
            // What a shell says.
            let missing = e.kind() == io::ErrorKind::NotFound;
            return Ok(if missing { 127 } else { 126 });
        }
    };
    may_have_started();
    let pid = child.id() as libc::pid_t;
    *pid_of_command = Some(pid);
    drop(pid_of_command);
    let mut told = false;
    while !has_ended(pid)? {
        if !told && session.is_closed() {
            say(&format!(
                "entrepot: warning: lost the connection to worker `{}`, so other commands may run there now",
                worker.name
            ));
            told = true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    handle.close();
    let _ = passing.join();
    let status = child.wait()?;
    let exit = match (status.code(), status.signal()) {
        (Some(code), _) => Exit::Code(code),
        (None, signal) => Exit::Signal(signal.unwrap_or(libc::SIGKILL)),
    };
    if exit.code() == FAILED {
        // Nothing else tells it from a failure of entrepot.
        say(&format!(
            "entrepot: the command itself ended with exit code {FAILED}"
        ));
    }
    Ok(exit.code())
}

fn lock(pid: &Mutex<Option<libc::pid_t>>) -> MutexGuard<'_, Option<libc::pid_t>> {
    pid.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whoever stops a whole tree of processes may get to `ssh` a moment before they
/// get to us. Then the signal ends this process, not the lost connection.
fn give_signals_time() {
    std::thread::sleep(Duration::from_millis(500));
}

/// Whether this process belongs to what a terminal is running.
fn has_terminal() -> bool {
    use std::os::fd::AsRawFd as _;
    File::open("/dev/tty").is_ok_and(|tty| {
        // SAFETY: no memory is involved, and `tty` is open.
        unsafe { libc::tcgetpgrp(tty.as_raw_fd()) == libc::getpgrp() }
    })
}

/// Whether the command has ended, without giving its number to others yet.
fn has_ended(pid: libc::pid_t) -> Result<bool> {
    // SAFETY: an all-zero `siginfo_t` is a valid value of that plain C struct.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // SAFETY: `info` is writable for the call.
    let result = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &raw mut info, flags) };
    ensure!(
        result == 0 || io::Error::last_os_error().kind() == io::ErrorKind::Interrupted,
        "could not wait for the command: {}",
        io::Error::last_os_error()
    );
    // SAFETY: `waitid` has filled it in, or it is still zero.
    Ok(result == 0 && unsafe { info.si_pid() } != 0)
}
