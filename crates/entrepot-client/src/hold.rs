//! Running a command here while it holds a slot of a worker, for work that uses
//! that machine without entrepot.

use crate::config::Worker;
use crate::run::{RunOptions, Session, is_ignored, may_have_started, say};
use entrepot_core::protocol::Exit;
use jdx_err::{OptionExt as _, Result, ensure};
use signal_hook::iterator::Signals;
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::unix::process::ExitStatusExt as _;
use std::process::Command;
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
    let quiet = RunOptions::default();
    let session = Session::open(worker, &quiet)?;
    session.wait_for_slot(options.first, options.max_wait)?;

    let wanted = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];
    // From here on this process has to stay, because the slot goes with it.
    let mut signals = Signals::new(wanted.into_iter().filter(|s| !is_ignored(*s)))?;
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
    let handle = signals.handle();
    let passing = std::thread::spawn(move || {
        for signal in signals.forever() {
            // A terminal sends these to the command as well.
            let twice = matches!(signal, libc::SIGINT | libc::SIGQUIT) && has_terminal();
            if !twice {
                // SAFETY: no memory is involved. The command is only collected
                // after this thread has ended, so nothing else has its number.
                unsafe { libc::kill(pid, signal) };
            }
        }
    });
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
    Ok(exit.code())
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
