//! Being a Windows service. Such a program has to answer Windows, and its output
//! goes nowhere, so messages go to the event log.

use entrepot_worker::machine::wide;
use jdx_err::{Context as _, Report, Result};
use std::ffi::{OsStr, c_void};
use std::io;
use std::panic;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread;
use windows_sys::Win32::Foundation::{
    ERROR_CALL_NOT_IMPLEMENTED, ERROR_FAILED_SERVICE_CONTROLLER_CONNECT,
    ERROR_SERVICE_SPECIFIC_ERROR, NO_ERROR,
};
use windows_sys::Win32::System::EventLog::{
    EVENTLOG_INFORMATION_TYPE, EVENTLOG_WARNING_TYPE, RegisterEventSourceW, ReportEventW,
};
use windows_sys::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP,
    SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING,
    SERVICE_STATUS, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    SetServiceStatus, StartServiceCtrlDispatcherW,
};

/// The name of its messages in the event log.
const SOURCE: &str = "entrepot-health";

/// Windows calls `main` without a way to hand it something.
static CONFIG: OnceLock<PathBuf> = OnceLock::new();
/// Ends `main`: with nothing if Windows asks for it, or with what went wrong.
static END: Mutex<Option<Sender<Result<()>>>> = Mutex::new(None);
/// Where to tell Windows how the service is.
static STATUS: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
/// Null unless this is a service.
static EVENTS: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// Returns when the service was stopped, or `false` at once if somebody started
/// this program in another way.
pub fn serve(config: &Path) -> Result<bool> {
    let _ = CONFIG.set(config.to_owned());
    // Windows ignores the name of a service that has its program for itself.
    let mut name = [0u16];
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: the table ends with an empty entry and lives until the call returns.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } != 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT as i32) {
        return Ok(false);
    }
    Err(error).context("can't run as a service")
}

/// Windows calls it in a thread of its own, and waits for its end when the service
/// stops. So another thread does the work, which ends with the program.
unsafe extern "system" fn main(_: u32, _: *mut *mut u16) {
    let source = wide(OsStr::new(SOURCE));
    // SAFETY: `source` ends in NUL, and null means this machine.
    EVENTS.store(
        unsafe { RegisterEventSourceW(null(), source.as_ptr()) },
        Ordering::SeqCst,
    );
    let (send, end) = mpsc::channel();
    *END.lock().expect("no thread fails with it") = Some(send.clone());
    // SAFETY: the name ends in NUL, and `control` doesn't use the pointer.
    let status = unsafe { RegisterServiceCtrlHandlerExW([0].as_ptr(), Some(control), null()) };
    STATUS.store(status, Ordering::SeqCst);
    tell(SERVICE_RUNNING, 0);
    let config = CONFIG.get().expect("it was set before");
    let work = thread::Builder::new().spawn(move || {
        // Otherwise Windows would take a service that does nothing for a running one.
        let result = panic::catch_unwind(|| crate::report(config))
            .unwrap_or_else(|_| Err(Report::msg("entrepot has a bug and can't go on")));
        let _ = send.send(result);
    });
    let ended = match work {
        Ok(_) => end.recv().unwrap_or_else(|e| Err(e.into())),
        Err(error) => Err(error.into()),
    };
    match ended {
        Ok(()) => tell(SERVICE_STOPPED, 0),
        Err(error) => {
            crate::log(true, format_args!("{error:#}"));
            tell(SERVICE_STOPPED, 1);
        }
    }
}

unsafe extern "system" fn control(what: u32, _: u32, _: *mut c_void, _: *mut c_void) -> u32 {
    match what {
        // Nothing has to be finished.
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            if let Ok(end) = END.lock()
                && let Some(end) = &*end
            {
                let _ = end.send(Ok(()));
            }
        }
        SERVICE_CONTROL_INTERROGATE => {}
        _ => return ERROR_CALL_NOT_IMPLEMENTED,
    }
    NO_ERROR
}

fn tell(state: u32, code: u32) {
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN,
        dwWin32ExitCode: match code {
            0 => NO_ERROR,
            _ => ERROR_SERVICE_SPECIFIC_ERROR,
        },
        dwServiceSpecificExitCode: code,
        ..Default::default()
    };
    // SAFETY: Windows gave the handle, which is never closed. If it is null, the
    // call fails, and Windows ends the service itself.
    unsafe { SetServiceStatus(STATUS.load(Ordering::SeqCst), &raw const status) };
}

/// Does nothing if this isn't a service.
pub fn event(bad: bool, message: &str) {
    let events = EVENTS.load(Ordering::SeqCst);
    if events.is_null() {
        return;
    }
    let kind = if bad {
        EVENTLOG_WARNING_TYPE
    } else {
        EVENTLOG_INFORMATION_TYPE
    };
    let message = wide(OsStr::new(message));
    // SAFETY: the log is open and never closed, and the one text ends in NUL.
    unsafe {
        ReportEventW(
            events,
            kind,
            0,
            1,
            null_mut(),
            1,
            0,
            &message.as_ptr(),
            null(),
        )
    };
}
