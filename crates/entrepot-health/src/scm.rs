//! Windows's services, from the service control manager. It tells every service
//! about the others, unless one was set up to hide.

use crate::checks::State;
use entrepot_worker::machine::wide;
use jdx_err::{Context as _, Result};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::OsStringExt as _;
use std::ptr::null;
use windows_sys::Win32::Foundation::{
    ERROR_MORE_DATA, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_NEVER_STARTED,
    ERROR_SERVICE_SPECIFIC_ERROR,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ENUM_SERVICE_STATUS_PROCESSW, EnumServicesStatusExW, OpenSCManagerW,
    OpenServiceW, QUERY_SERVICE_CONFIGW, QueryServiceConfigW, QueryServiceStatus,
    SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_CONNECT, SC_MANAGER_ENUMERATE_SERVICE,
    SERVICE_INACTIVE, SERVICE_PAUSED, SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_RUNNING,
    SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STOP_PENDING, SERVICE_WIN32,
};

#[derive(Debug, Clone, Copy)]
struct Status {
    state: u32,
    /// How it ended the last time.
    ended: u32,
    /// Counts instead if `ended` says so.
    own: u32,
}

/// The manager, or one of its services.
struct Handle(SC_HANDLE);

impl Handle {
    fn new(handle: SC_HANDLE) -> io::Result<Self> {
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    fn manager(rights: u32) -> Result<Self> {
        // SAFETY: both names may be null, for this machine and its usual list.
        Self::new(unsafe { OpenSCManagerW(null(), null(), rights) })
            .context("Windows doesn't show its services")
    }

    fn service(&self, name: &str, rights: u32) -> io::Result<Self> {
        let name = wide(OsStr::new(name));
        // SAFETY: the manager is open, and `name` ends in NUL.
        Self::new(unsafe { OpenServiceW(self.0, name.as_ptr(), rights) })
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: it is open, and nobody uses it afterwards.
        unsafe { CloseServiceHandle(self.0) };
    }
}

pub fn check(name: &str) -> Result<(State, String)> {
    let manager = Handle::manager(SC_MANAGER_CONNECT)?;
    let service = match manager.service(name, SERVICE_QUERY_STATUS) {
        Err(e) if is(&e, ERROR_SERVICE_DOES_NOT_EXIST) => {
            return Ok((State::Fail, format!("{name} doesn't exist")));
        }
        service => service.with_context(|| format!("Windows doesn't show {name}"))?,
    };
    let mut status = SERVICE_STATUS::default();
    // SAFETY: the service is open and `status` is writable for the call.
    if unsafe { QueryServiceStatus(service.0, &raw mut status) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let status = Status {
        state: status.dwCurrentState,
        ended: status.dwWin32ExitCode,
        own: status.dwServiceSpecificExitCode,
    };
    Ok(judge(name, status))
}

fn is(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == Some(code as i32)
}

fn judge(name: &str, status: Status) -> (State, String) {
    let why = match status.state {
        SERVICE_RUNNING => return (State::Ok, format!("{name} is running")),
        SERVICE_START_PENDING => "it is starting".to_owned(),
        SERVICE_STOP_PENDING => "it is stopping".to_owned(),
        SERVICE_PAUSED => "it is paused".to_owned(),
        _ => match status.ended {
            ERROR_SERVICE_NEVER_STARTED => "it never did".to_owned(),
            ERROR_SERVICE_SPECIFIC_ERROR => format!("exit code {} of its own", status.own),
            code => format!("exit code {code}"),
        },
    };
    (State::Fail, format!("{name} isn't running ({why})"))
}

/// Those that don't run and ended with an error. Some of Windows's own always do,
/// so they don't count.
pub fn failed() -> Result<Vec<String>> {
    let manager = Handle::manager(SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE)?;
    let mut names = Vec::new();
    // Numbers, because what Windows writes there has to begin at a multiple of 8.
    let mut buffer = vec![0u64; 8 << 10];
    let size = size_of_val(&buffer[..]) as u32;
    let mut next = 0;
    loop {
        let (mut missing, mut count) = (0, 0);
        // SAFETY: the manager is open, and the buffer is writable for `size` bytes.
        let done = unsafe {
            EnumServicesStatusExW(
                manager.0,
                SC_ENUM_PROCESS_INFO,
                SERVICE_WIN32,
                SERVICE_INACTIVE,
                buffer.as_mut_ptr().cast(),
                size,
                &raw mut missing,
                &raw mut count,
                &raw mut next,
                null(),
            )
        };
        let error = io::Error::last_os_error();
        let more = done == 0 && is(&error, ERROR_MORE_DATA) && count > 0;
        if done == 0 && !more {
            return Err(error).context("Windows doesn't list its services");
        }
        let list = buffer.as_ptr().cast::<ENUM_SERVICE_STATUS_PROCESSW>();
        // SAFETY: Windows wrote `count` of them there, and the buffer stays as it is
        // while they are used.
        let list = unsafe { std::slice::from_raw_parts(list, count as usize) };
        for service in list {
            let ended = service.ServiceStatusProcess.dwWin32ExitCode;
            if ended != 0 && ended != ERROR_SERVICE_NEVER_STARTED {
                // SAFETY: it points to text in the buffer that ends in NUL.
                names.push(unsafe { text(service.lpServiceName) });
            }
        }
        if !more {
            break;
        }
    }
    let windows = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    // If it can't be known whose it is, it counts.
    names.retain(|name| !program(&manager, name).is_ok_and(|path| within(&path, &windows)));
    Ok(names)
}

/// The command that starts a service.
fn program(manager: &Handle, name: &str) -> io::Result<String> {
    let service = manager.service(name, SERVICE_QUERY_CONFIG)?;
    // Windows never needs more.
    let mut buffer = [0u64; 1 << 10];
    let size = size_of_val(&buffer) as u32;
    let config = buffer.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
    let mut missing = 0;
    // SAFETY: the service is open, and the buffer is writable for `size` bytes.
    if unsafe { QueryServiceConfigW(service.0, config, size, &raw mut missing) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Windows filled it in, with a pointer to text in the buffer that ends
    // in NUL.
    Ok(unsafe { text((*config).lpBinaryPathName) })
}

fn within(command: &str, windows: &str) -> bool {
    let command = command.trim_start_matches('"').to_ascii_lowercase();
    [windows, "%SystemRoot%", r"\SystemRoot"]
        .iter()
        .any(|dir| command.starts_with(&format!(r"{}\", dir.to_ascii_lowercase())))
}

/// # Safety
///
/// `start` has to point to text that ends in NUL.
unsafe fn text(start: *const u16) -> String {
    let mut length = 0;
    // SAFETY: the NUL comes at the latest where the text ends.
    while unsafe { *start.add(length) } != 0 {
        length += 1;
    }
    // SAFETY: all of these were just read.
    let text = unsafe { std::slice::from_raw_parts(start, length) };
    OsString::from_wide(text).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Services::SERVICE_STOPPED;

    #[test]
    fn only_a_running_service_is_fine() {
        let judge = |state, ended| {
            let status = Status {
                state,
                ended,
                own: 7,
            };
            judge("a", status)
        };
        assert_eq!(judge(SERVICE_RUNNING, 0).0, State::Ok);
        for (state, ended, why) in [
            (SERVICE_STOPPED, 0, "(exit code 0)"),
            (SERVICE_STOPPED, 5, "(exit code 5)"),
            (SERVICE_STOPPED, 1066, "(exit code 7 of its own)"),
            (SERVICE_STOPPED, 1077, "(it never did)"),
            (SERVICE_START_PENDING, 0, "(it is starting)"),
            (SERVICE_PAUSED, 0, "(it is paused)"),
        ] {
            let (state, text) = judge(state, ended);
            assert_eq!(state, State::Fail);
            assert!(text.contains(why), "{text}");
        }
    }

    #[test]
    fn the_real_services_can_be_read() {
        // The event log always runs.
        assert_eq!(check("EventLog").unwrap().0, State::Ok);
        let (state, text) = check("no-such-service").unwrap();
        assert_eq!(state, State::Fail);
        assert!(text.contains("doesn't exist"), "{text}");
        failed().unwrap();
        let manager = Handle::manager(SC_MANAGER_CONNECT).unwrap();
        let command = program(&manager, "EventLog").unwrap();
        let windows = std::env::var("SystemRoot").unwrap();
        assert!(within(&command, &windows), "{command}");
    }

    #[test]
    fn windows_own_programs_are_told_from_others() {
        let within = |command| within(command, r"C:\WINDOWS");
        assert!(within(r"C:\Windows\System32\svchost.exe -k a"));
        assert!(within(r#""C:\windows\system32\a.exe""#));
        assert!(within(r"%systemroot%\system32\a.exe"));
        assert!(!within(r"C:\WindowsTools\a.exe"));
        assert!(!within(r#""C:\Program Files\a\a.exe" C:\Windows\"#));
    }
}
