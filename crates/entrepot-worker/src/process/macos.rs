//! macOS: nobody can adopt orphans, and the system hides the environment of its
//! own programs, such as `sh`. But each process has a number that is never used
//! again, and keeps that of the process that started it, even when that one has
//! ended. So a run is watched while it goes on, and the numbers of all its
//! processes are noted, also in a file for the case that the worker is killed.

use super::{MARKER, Process};
use std::collections::{HashMap, HashSet};
use std::ffi::CStr;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::mem::{size_of, zeroed};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

/// Not possible here.
pub fn adopt_orphans() {}

/// What is known about a run's processes.
#[derive(Default)]
struct Seen {
    keys: HashSet<u64>,
    /// None if it can't be written, as on a full disk.
    record: Option<File>,
}

type Runs = HashMap<String, Arc<Mutex<Seen>>>;

static RUNS: LazyLock<Mutex<Runs>> = LazyLock::new(Mutex::default);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Beside the run's temporary directory, where a command that empties that
/// doesn't delete it.
fn record_path(id: &str) -> PathBuf {
    crate::job::temp_dir(id).with_extension("processes")
}

impl Seen {
    /// Go on with what was noted, if anything.
    fn open(id: &str) -> Self {
        let path = record_path(id);
        Self {
            keys: read_record(&path).unwrap_or_default(),
            record: None,
        }
    }

    fn note(&mut self, keys: impl Iterator<Item = u64>) {
        let mut text = String::new();
        for key in keys {
            if self.keys.insert(key) {
                text += &format!("{key:016x}\n");
            }
        }
        if let Some(record) = &mut self.record
            && !text.is_empty()
        {
            // The last one may have been written only in part, on a full disk.
            let _ = record.write_all(format!("\n{text}").as_bytes());
        }
    }
}

/// The numbers begin again when the machine starts.
fn boot() -> Option<String> {
    let mut text = [0u8; 64];
    let size = sysctl_into(c"kern.bootsessionuuid", &mut text)?;
    let text = CStr::from_bytes_until_nul(&text[..size]).ok()?;
    Some(text.to_str().ok()?.to_owned())
}

fn read_record(path: &Path) -> Option<HashSet<u64>> {
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    // Everybody can create files in that directory, and this names processes to
    // kill.
    // SAFETY: no memory is involved.
    if file.metadata().ok()?.uid() != unsafe { libc::geteuid() } {
        return None;
    }
    let text = io::read_to_string(file).ok()?;
    let mut lines = text.lines();
    (lines.next()? == boot()?).then(|| {
        lines
            // Part of one would be another number.
            .filter(|line| line.len() == 16)
            .filter_map(|line| u64::from_str_radix(line, 16).ok())
            .collect()
    })
}

fn create_record(path: &Path) -> Option<File> {
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .ok()?;
    writeln!(file, "{}", boot()?).ok()?;
    Some(file)
}

/// Note all processes of a run from now on. Call this before the first one is
/// started. It ends with [`forget`].
pub fn watch(id: &str) {
    let mut runs = lock(&RUNS);
    if runs.contains_key(id) {
        return;
    }
    let mut seen = Seen::open(id);
    seen.record = create_record(&record_path(id));
    // For whoever looks after this process was killed.
    seen.note([own().key].into_iter());
    let seen = Arc::new(Mutex::new(seen));
    runs.insert(id.to_owned(), Arc::clone(&seen));
    std::thread::spawn(move || follow(&seen));
}

/// Look for new processes whenever one of the known ones starts another. The
/// one in between may end at once, and then nothing leads to the last one.
fn follow(seen: &Arc<Mutex<Seen>>) {
    // SAFETY: no memory is involved, and the result is checked.
    let queue = match unsafe { libc::kqueue() } {
        -1 => None,
        // SAFETY: it was just opened, and nothing else has it.
        fd => Some(unsafe { OwnedFd::from_raw_fd(fd) }),
    };
    let mut told = HashSet::new();
    let own = own();
    // Only this thread has it once the run is forgotten.
    while Arc::strong_count(seen) > 1 {
        let mut found = {
            let mut seen = lock(seen);
            let found = super::family(&seen.keys, |_| false);
            seen.note(found.iter().map(|process| process.key));
            found
        };
        found.push(own);
        found.retain(|process| told.insert(process.key));
        let Some(queue) = &queue else {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        };
        for process in &found {
            tell_forks(queue, process.pid);
        }
        // They can have started others before that.
        if found.is_empty() {
            wait_for_fork(queue);
        }
    }
}

fn tell_forks(queue: &OwnedFd, pid: libc::pid_t) {
    // SAFETY: an all-zero `kevent` is a valid value of that plain C struct.
    let mut event: libc::kevent = unsafe { zeroed() };
    event.ident = pid as usize;
    event.filter = libc::EVFILT_PROC;
    event.flags = libc::EV_ADD | libc::EV_CLEAR;
    event.fflags = libc::NOTE_FORK;
    // If it fails, the process has ended.
    // SAFETY: one event is read, none is written, and there is no timeout.
    unsafe {
        libc::kevent(
            queue.as_raw_fd(),
            &raw const event,
            1,
            null_mut(),
            0,
            null_mut(),
        )
    };
}

fn wait_for_fork(queue: &OwnedFd) {
    // SAFETY: an all-zero `kevent` is a valid value of that plain C struct.
    let mut events: [libc::kevent; 32] = unsafe { zeroed() };
    let timeout = libc::timespec {
        tv_sec: 0,
        tv_nsec: 50_000_000,
    };
    // SAFETY: `events` is writable for as many as are asked for.
    unsafe {
        libc::kevent(
            queue.as_raw_fd(),
            null_mut(),
            0,
            events.as_mut_ptr(),
            events.len() as libc::c_int,
            &raw const timeout,
        );
    }
}

/// Every process of a run.
pub fn processes(id: &str) -> Vec<libc::pid_t> {
    let seen = lock(&RUNS).get(id).cloned();
    // Without one, this is about the run of a worker that was killed.
    let seen = seen.unwrap_or_else(|| Arc::new(Mutex::new(Seen::open(id))));
    let mut seen = lock(&seen);
    let marker = format!("{MARKER}={id}");
    let found = super::family(&seen.keys, |pid| {
        environment(pid)
            .split(|b| *b == 0)
            .any(|v| v == marker.as_bytes())
    });
    seen.note(found.iter().map(|process| process.key));
    found.into_iter().map(|process| process.pid).collect()
}

/// All of the run's processes have ended.
pub fn forget(id: &str) {
    if processes(id).is_empty() {
        lock(&RUNS).remove(id);
        let _ = fs::remove_file(record_path(id));
    }
}

/// `struct proc_uniqidentifierinfo`, which the `libc` crate doesn't have.
#[repr(C)]
struct Identity {
    uuid: [u8; 16],
    unique: u64,
    parent: u64,
    versions: [i32; 2],
    reserved: [u64; 2],
}

const PROC_PIDUNIQIDENTIFIERINFO: libc::c_int = 17;

/// # Safety
///
/// `T` must be the plain C struct that belongs to `flavor`.
unsafe fn info<T>(pid: libc::pid_t, flavor: libc::c_int) -> Option<T> {
    // SAFETY: all-zero is a valid value of such a struct.
    let mut info: T = unsafe { zeroed() };
    let size = size_of::<T>() as libc::c_int;
    // SAFETY: `info` is writable for `size` bytes.
    let got = unsafe { libc::proc_pidinfo(pid, flavor, 0, (&raw mut info).cast(), size) };
    (got == size).then_some(info)
}

pub(super) fn own() -> Process {
    look(std::process::id() as libc::pid_t).expect("a process can look at itself")
}

pub(super) fn list() -> Vec<libc::pid_t> {
    // SAFETY: without a buffer, it only says how many there are.
    let count = unsafe { libc::proc_listallpids(null_mut(), 0) };
    // Others can start meanwhile.
    let mut pids = vec![0; usize::try_from(count).unwrap_or(0) + 256];
    let size = (pids.len() * size_of::<libc::pid_t>()) as libc::c_int;
    // SAFETY: `pids` is writable for `size` bytes.
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    pids.truncate(usize::try_from(count).unwrap_or(0));
    pids
}

/// None also for one that has ended and that its parent hasn't collected.
pub(super) fn look(pid: libc::pid_t) -> Option<Process> {
    // SAFETY: these are the structs of these flavors.
    let (identity, state) = unsafe {
        (
            info::<Identity>(pid, PROC_PIDUNIQIDENTIFIERINFO)?,
            info::<libc::proc_bsdinfo>(pid, libc::PROC_PIDTBSDINFO)?,
        )
    };
    let dead = state.pbi_status == libc::SZOMB;
    Some(Process {
        pid,
        key: identity.unique,
        parent: identity.parent,
        // SAFETY: no memory is involved.
        session: unsafe { libc::getsid(pid) },
        started: identity.unique,
        halted: state.pbi_status == libc::SSTOP || dead,
        dead,
    })
}

/// The variables a process was started with, if the system tells.
fn environment(pid: libc::pid_t) -> Vec<u8> {
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size = 0;
    let mut call = |buffer: *mut libc::c_void, size: &mut usize| {
        // SAFETY: `name` has three parts, and `buffer` is null or writable for
        // `size` bytes.
        unsafe { libc::sysctl(name.as_mut_ptr(), 3, buffer, size, null_mut(), 0) == 0 }
    };
    if !call(null_mut(), &mut size) {
        return vec![];
    }
    let mut bytes = vec![0; size];
    if !call(bytes.as_mut_ptr().cast(), &mut size) {
        return vec![];
    }
    bytes.truncate(size);
    // How many arguments there are, the program's path, zeros, the arguments
    // and then the variables.
    let Some((count, rest)) = bytes.split_first_chunk::<4>() else {
        return vec![];
    };
    let path = rest.iter().position(|b| *b == 0).unwrap_or(rest.len());
    let rest = &rest[path..];
    let zeros = rest.iter().take_while(|b| **b == 0).count();
    let count = usize::try_from(i32::from_ne_bytes(*count)).unwrap_or(0);
    let mut parts = rest[zeros..].splitn(count + 1, |b| *b == 0);
    parts.nth(count).unwrap_or_default().to_vec()
}

fn sysctl_into(name: &CStr, buffer: &mut [u8]) -> Option<usize> {
    let mut size = buffer.len();
    // SAFETY: `name` ends in NUL and `buffer` is writable for `size` bytes.
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            &raw mut size,
            null_mut(),
            0,
        )
    };
    (result == 0).then_some(size)
}

/// A number that the system knows by this name.
pub trait Number: Copy {
    fn from_bytes(bytes: &[u8]) -> Option<Self>;
}

impl Number for u64 {
    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        Some(Self::from_ne_bytes(bytes.try_into().ok()?))
    }
}

impl Number for i32 {
    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        Some(Self::from_ne_bytes(bytes.try_into().ok()?))
    }
}

pub fn sysctl<T: Number>(name: &CStr) -> Option<T> {
    let mut buffer = [0; 8];
    let size = sysctl_into(name, &mut buffer)?;
    T::from_bytes(&buffer[..size])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};

    #[test]
    fn a_record_counts_line_by_line_and_until_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x");
        let mut record = create_record(&path).unwrap();
        let mut seen = Seen::default();
        // The disk was full for a moment, and later the machine stopped.
        write!(record, "\n{:016x}\n00000", 0xa).unwrap();
        seen.record = Some(record);
        seen.note([0xb1].into_iter());
        write!(seen.record.unwrap(), "\n{:016x}\n000000c", 0xb2).unwrap();
        assert_eq!(read_record(&path), Some(HashSet::from([0xa, 0xb1, 0xb2])));
        let text = fs::read_to_string(&path).unwrap();
        let other = text.replacen(&boot().unwrap(), "earlier", 1);
        assert_ne!(other, text);
        fs::write(&path, other).unwrap();
        assert_eq!(read_record(&path), None);
    }

    #[test]
    fn arguments_are_not_the_environment() {
        // One of the system's own programs would hide it.
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "process::macos::tests::sleeper", "--ignored"])
            .arg("A=1")
            .env("SLEEPER", "1")
            .stdout(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let has = |text: &[u8]| {
            let environment = environment(child.id() as libc::pid_t);
            environment.split(|b| *b == 0).any(|v| v == text)
        };
        let found = (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            has(b"SLEEPER=1")
        });
        let argument = has(b"A=1");
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(found && !argument);
    }

    #[test]
    #[ignore = "only started by another test"]
    fn sleeper() {
        if std::env::var_os("SLEEPER").is_some() {
            std::thread::sleep(Duration::from_secs(30));
        }
    }
}
