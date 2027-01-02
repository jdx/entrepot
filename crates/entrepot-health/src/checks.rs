//! The checks themselves. One that can't be carried out is a warning, never fine.

mod packages;
mod updates;

#[cfg(unix)]
use crate::config::Worker;
use crate::config::{self, Config, Disk, FailedServices, Memory, Service};
#[cfg(unix)]
use crate::kernel::Kills;
#[cfg(target_os = "macos")]
use crate::launchd;
#[cfg(windows)]
use crate::scm;
use entrepot_core::size::Size;
use entrepot_worker::machine::{self, Work};
use entrepot_worker::space::Space;
#[cfg(unix)]
use jdx_err::Context as _;
use jdx_err::{Result, bail, ensure};
use serde::Serialize;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

/// For all checks together, so that a report comes each minute even if nothing
/// answers.
const ALL: Duration = Duration::from_secs(30);

const SYSTEM: &str = if cfg!(windows) { "Windows" } else { "macOS" };

/// Of which the numbers are sent. All are checked. `report.ts` has it as well.
pub const MOST_DISKS: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Ok,
    Warn,
    Fail,
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ok => "fine",
            Self::Warn => "warning",
            Self::Fail => "failing",
        })
    }
}

/// In minutes. A job that a timer starts counts as failed until its next run, so
/// one that runs every half hour gets another try. `[service]` is for what always
/// has to run.
const FAILED_WAIT: u32 = 45;
/// In minutes. A build can take most of the memory for a moment.
const MEMORY_WAIT: u32 = 5;

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub name: String,
    pub state: State,
    /// One sentence without a full stop, for a mail.
    pub text: String,
    /// It has happened, so nobody has to look a second time.
    pub certain: bool,
    /// Minutes that it has to go on before the hub calls it a problem. Without
    /// this, two reports in a row are enough.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait: Option<u32>,
}

impl Check {
    fn new(name: impl Into<String>, (state, text): (State, String)) -> Self {
        Self {
            name: name.into(),
            state,
            text,
            certain: false,
            wait: None,
        }
    }

    fn wait(mut self, minutes: u32) -> Self {
        self.wait = Some(minutes);
        self
    }

    fn hint(mut self, hint: Option<&String>) -> Self {
        if let Some(hint) = hint.filter(|_| self.state != State::Ok) {
            self.text = format!("{}. {hint}", self.text);
        }
        self
    }
}

/// What the checks found, and the numbers for the page.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub checks: Vec<Check>,
    pub figures: Figures,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Figures {
    pub system: &'static str,
    /// How many programs can run at the same moment.
    pub threads: usize,
    /// In percent, since the last look.
    pub cpu: Option<u8>,
    /// 1-minute and 5-minute load averages, when reported by the OS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load: Option<[f64; 2]>,
    pub memory: Option<MemoryFigures>,
    /// The fullest of those that are checked.
    pub disks: Vec<DiskFigures>,
    /// Running and queued entrepot worker jobs, when `[worker]` is configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jobs: Option<JobFigures>,
}

/// Active worker jobs read strictly read-only from `<worker.dir>/queue`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct JobFigures {
    pub running: u32,
    pub queued: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slots: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_wait_s: Option<u32>,
}

/// In bytes.
#[derive(Debug, Clone, Serialize)]
pub struct MemoryFigures {
    pub available: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiskFigures {
    pub path: String,
    pub free: u64,
    pub total: u64,
    /// As the check counts, since a part can be kept for root.
    pub percent: u8,
}

/// Programs that the kernel killed because memory ran out.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Count {
    /// The whole machine had none left.
    pub machine: usize,
    /// A service or container reached a limit of its own.
    pub limit: usize,
}

pub struct Checks {
    config: Config,
    disks: Disks,
    /// Services that failed at the last look.
    #[cfg(target_os = "linux")]
    failed: Vec<String>,
    updates: updates::Cache,
    packages: packages::Reader,
    #[cfg(unix)]
    jobs: WorkerJobs,
    /// Only Linux says in a log which programs it killed.
    #[cfg(unix)]
    kills: Option<Result<Kills, String>>,
    work: Option<Work>,
}

impl Checks {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            disks: Disks::default(),
            #[cfg(target_os = "linux")]
            failed: Vec::new(),
            updates: updates::Cache::default(),
            packages: packages::Reader::default(),
            #[cfg(unix)]
            jobs: WorkerJobs::default(),
            #[cfg(unix)]
            kills: cfg!(target_os = "linux").then(|| Kills::open().map_err(|e| e.to_string())),
            work: machine::work(),
        }
    }

    pub fn all(&mut self) -> Outcome {
        let end = Instant::now() + ALL;
        let mut all = Vec::new();
        let work = machine::work();
        let now = machine::memory();
        let mut figures = Figures {
            system: std::env::consts::OS,
            threads: thread::available_parallelism().map_or(0, usize::from),
            cpu: work
                .zip(self.work)
                .and_then(|(now, before)| now.since(&before)),
            load: machine::load(),
            memory: now.map(|memory| MemoryFigures {
                available: memory.available,
                total: memory.total,
            }),
            disks: Vec::new(),
            jobs: None,
        };
        self.work = work;
        if let Some(limits) = &self.config.memory {
            #[cfg(windows)]
            let kills = Ok(Count::default());
            #[cfg(unix)]
            let kills = match &mut self.kills {
                Some(Ok(kills)) => kills.count().map_err(|e| e.to_string()),
                Some(Err(error)) => Err(error.clone()),
                None => Ok(Count::default()),
            };
            #[cfg(not(target_os = "linux"))]
            let critical = machine::memory_is_critical();
            #[cfg(target_os = "linux")]
            let critical = Some(false);
            all.push(memory(limits, now, kills, critical));
        }
        for (path, limits) in &self.config.disk {
            let name = config::disk_name(path);
            let measured = self.disks.space(path, end);
            if let Ok(DiskMeasurement {
                space: Ok(space), ..
            }) = &measured
            {
                figures.disks.push(DiskFigures {
                    path: path.display().to_string(),
                    free: space.free,
                    total: space.total,
                    percent: space.percent(),
                });
            }
            let outcome = disk_outcome(measured, limits);
            all.push(Check::new(name, outcome).hint(limits.hint.as_ref()));
        }
        // The page has space for few.
        figures.disks.sort_by_key(|disk| Reverse(disk.percent));
        figures.disks.truncate(MOST_DISKS);
        for (name, service) in &self.config.service {
            let outcome = attempt(running(service, end));
            let name = config::service_name(name);
            all.push(Check::new(name, outcome).hint(service.hint.as_ref()));
        }
        if let Some(limits) = &self.config.failed_services {
            #[cfg(target_os = "linux")]
            let outcome = failed(limits, &mut self.failed, end);
            #[cfg(not(target_os = "linux"))]
            let outcome = failed(limits, end);
            all.push(failed_services(outcome));
        }
        #[cfg(unix)]
        if let Some(worker) = &self.config.worker {
            figures.jobs = self.jobs.read(worker, end);
        }
        if let Some(packages) = &self.config.bootstrap_packages {
            all.push(self.packages.check(&packages.summary, end));
        }
        if self.config.updates.is_some() {
            all.push(self.updates.check(end));
        }
        Outcome {
            checks: all,
            figures,
        }
    }

    /// The last outcome has arrived.
    pub fn reported(&mut self) {
        #[cfg(unix)]
        if let Some(Ok(kills)) = &mut self.kills {
            kills.reported();
        }
    }
}

/// Worker queue scan that hasn't answered yet.
#[cfg(unix)]
#[derive(Default)]
struct WorkerJobs(Option<Receiver<Option<JobFigures>>>);

#[cfg(unix)]
impl WorkerJobs {
    fn read(&mut self, worker: &Worker, end: Instant) -> Option<JobFigures> {
        let limit = left(end, Duration::from_secs(5)).ok()?;
        self.ask(worker, limit, scan_worker_jobs)
    }

    /// Run at most one queue scan in flight so a hung filesystem can't stall
    /// health reports or accumulate threads across cycles.
    fn ask(
        &mut self,
        worker: &Worker,
        limit: Duration,
        scan: fn(&Path, Option<u32>) -> Option<JobFigures>,
    ) -> Option<JobFigures> {
        let answer = match self.0.take() {
            Some(answer) => answer,
            None => {
                let (send, answer) = mpsc::channel();
                let dir = worker.dir.clone();
                let max_jobs = worker.max_jobs;
                small_thread()
                    .spawn(move || {
                        let _ = send.send(scan(&dir, max_jobs));
                    })
                    .ok()?;
                answer
            }
        };
        match answer.recv_timeout(limit) {
            Ok(jobs) => jobs,
            Err(RecvTimeoutError::Timeout) => {
                self.0 = Some(answer);
                None
            }
            Err(RecvTimeoutError::Disconnected) => None,
        }
    }
}

/// Count live running and waiting tickets strictly read-only. Never writes,
/// deletes, follows ticket symlinks, or blocks on worker locks or special files.
#[cfg(unix)]
fn scan_worker_jobs(dir: &Path, max_jobs: Option<u32>) -> Option<JobFigures> {
    use std::fs::{self, OpenOptions, TryLockError};
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    let queue = dir.join("queue");
    let entries = match fs::read_dir(&queue) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return fs::metadata(dir)
                .ok()
                .filter(|m| m.is_dir())
                .map(|_| JobFigures {
                    running: 0,
                    queued: 0,
                    oldest_wait_s: None,
                    slots: max_jobs,
                });
        }
        Err(_) => return None,
    };
    let mut running = 0u32;
    let mut queued = 0u32;
    let mut oldest_wait_s = None;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some((num, job)) = name.split_once('-') else {
            continue;
        };
        if num.parse::<u64>().is_err() || job.is_empty() {
            continue;
        }
        match entry.file_type() {
            Ok(kind) if kind.is_file() => {}
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        }
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(entry.path())
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => continue,
            Err(_) => return None,
        };
        match file.metadata() {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        }
        // A live worker holds an exclusive flock on its ticket. If a shared
        // lock succeeds, the ticket belonged to a process that died; ignore it.
        match file.try_lock_shared() {
            Err(TryLockError::WouldBlock) => {}
            Ok(()) => continue,
            Err(TryLockError::Error(_)) => return None,
        }
        let mut buf = [0u8; 32];
        let n = loop {
            match file.read(&mut buf) {
                Ok(n) => break n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::NotFound => break 0,
                Err(_) => return None,
            }
        };
        let text = String::from_utf8_lossy(&buf[..n]);
        match text.split_whitespace().next() {
            Some("running") => running = running.saturating_add(1),
            Some("waiting") => {
                queued = queued.saturating_add(1);
                if let Some(seconds) = file
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.elapsed().ok())
                    .map(|d| d.as_secs().min(u32::MAX.into()) as u32)
                {
                    oldest_wait_s = oldest_wait_s.max(Some(seconds));
                }
            }
            _ => {}
        }
    }
    Some(JobFigures {
        running,
        queued,
        oldest_wait_s,
        slots: max_jobs,
    })
}

/// How long one of the checks may take.
fn left(end: Instant, limit: Duration) -> Result<Duration> {
    let left = end.saturating_duration_since(Instant::now());
    ensure!(!left.is_zero(), "the checks before it took too long");
    Ok(left.min(limit))
}

fn attempt(outcome: Result<(State, String)>) -> (State, String) {
    outcome.unwrap_or_else(|e| (State::Warn, format!("this can't be checked: {e:#}")))
}

fn memory(
    limits: &Memory,
    memory: Option<machine::Memory>,
    kills: Result<Count, String>,
    critical: Option<bool>,
) -> Check {
    let name = "memory";
    let available = memory.as_ref().map(|memory| {
        let (available, total) = (Size(memory.available), Size(memory.total));
        format!("{available} of {total} are available")
    });
    // Before anything that can't be checked, which would hide it.
    if let Ok(count) = &kills
        && count.machine > 0
    {
        let killed = programs(count.machine);
        let now = available.map_or(String::new(), |available| format!(" Now {available}."));
        let text = format!(
            "no memory was left, and the kernel killed {killed}.{now} \
             `journalctl -k -g oom-kill` shows which"
        );
        return Check {
            certain: true,
            ..Check::new(name, (State::Fail, text))
        };
    }
    if critical == Some(true) {
        let only = available.map_or(String::new(), |available| format!(". Only {available}"));
        let text = format!("{SYSTEM} says that memory is running out{only}");
        return Check::new(name, (State::Fail, text)).wait(MEMORY_WAIT);
    }
    let (Some(memory), Some(available)) = (memory, available) else {
        return Check::new(name, (State::Warn, "this can't be checked".to_owned()));
    };
    if critical.is_none() {
        let text = format!("{SYSTEM} doesn't say whether memory is running out. {available}");
        return Check::new(name, (State::Warn, text));
    }
    let count = match kills {
        Ok(count) => count,
        Err(error) => {
            let text = format!("the kernel's log can't be read: {error}. {available}");
            return Check::new(name, (State::Warn, text));
        }
    };
    let low = |limit: Size| memory.available < limit.0;
    if limits.warn_below.is_some_and(low) {
        return Check::new(name, (State::Warn, format!("only {available}"))).wait(MEMORY_WAIT);
    }
    // Then the limit did what it is for.
    let text = match count.limit {
        0 => available,
        limit => format!(
            "{available}; {} reached a limit of its own",
            programs(limit)
        ),
    };
    Check::new(name, (State::Ok, text))
}

fn programs(count: usize) -> String {
    match count {
        1 => "1 program".to_owned(),
        _ => format!("{count} programs"),
    }
}

/// There may be hardly any memory. The usual functions for threads end the
/// program if they can't start one, and take 2 MiB for each.
fn small_thread() -> thread::Builder {
    thread::Builder::new().stack_size(128 << 10)
}

/// Space and mount state read for a configured disk.
struct DiskMeasurement {
    space: Result<Space>,
    read_only: bool,
}

/// Disks that were asked for their space and haven't answered.
#[derive(Default)]
struct Disks(BTreeMap<PathBuf, Receiver<io::Result<Space>>>);

impl Disks {
    fn space(&mut self, path: &Path, end: Instant) -> Result<DiskMeasurement> {
        // Without its disk, a directory is part of another one.
        #[cfg(target_os = "linux")]
        let read_only = {
            let mounts = std::fs::read("/proc/self/mountinfo").context("can't list the disks")?;
            let Some(status) = mount_status(&mounts, path) else {
                bail!("no disk is mounted there");
            };
            status.read_only
        };
        #[cfg(not(target_os = "linux"))]
        let read_only = false;
        let space =
            left(end, Duration::from_secs(5)).and_then(|limit| self.ask(path, limit, measure));
        Ok(DiskMeasurement { space, read_only })
    }

    /// Nothing can end the question to a network disk that is gone. So a thread
    /// asks it, only one for each disk, and the other checks go on.
    fn ask(
        &mut self,
        path: &Path,
        limit: Duration,
        ask: fn(&Path) -> io::Result<Space>,
    ) -> Result<Space> {
        let answer = match self.0.remove(path) {
            Some(answer) => answer,
            None => {
                let (send, answer) = mpsc::channel();
                let path = path.to_owned();
                small_thread().spawn(move || {
                    let _ = send.send(ask(&path));
                })?;
                answer
            }
        };
        match answer.recv_timeout(limit) {
            Ok(space) => Ok(space?),
            Err(RecvTimeoutError::Timeout) => {
                self.0.insert(path.to_owned(), answer);
                bail!("the disk doesn't answer");
            }
            Err(RecvTimeoutError::Disconnected) => bail!("asking the disk failed"),
        }
    }
}

#[cfg(target_os = "linux")]
fn measure(path: &Path) -> io::Result<Space> {
    Space::of(path)
}

/// Without its disk, a directory is part of another one.
#[cfg(target_os = "macos")]
fn measure(path: &Path) -> io::Result<Space> {
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt as _;
    let name = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: an all-zero `statfs` is a valid value of that plain C struct.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `name` ends in NUL and `stat` is writable for the call.
    if unsafe { libc::statfs(name.as_ptr(), &raw mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the system ends the name with NUL.
    let at = unsafe { CStr::from_ptr(stat.f_mntonname.as_ptr()) };
    if Path::new(std::ffi::OsStr::from_bytes(at.to_bytes())) != path {
        return Err(io::Error::other("no disk is mounted there"));
    }
    Space::of(path)
}

/// Without its disk, a directory is part of another one.
#[cfg(windows)]
fn measure(path: &Path) -> io::Result<Space> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
    let name = machine::wide(path.as_os_str());
    // It is never longer than the path, apart from a `\` or a drive.
    let mut at = vec![0u16; name.len() + 300];
    // SAFETY: `name` ends in NUL and `at` is writable for the length that is given.
    if unsafe { GetVolumePathNameW(name.as_ptr(), at.as_mut_ptr(), at.len() as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    at.truncate(at.iter().position(|unit| *unit == 0).unwrap_or(at.len()));
    let same = |text: &str| {
        text.replace('/', r"\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    if same(&String::from_utf16_lossy(&at)) != same(&path.to_string_lossy()) {
        return Err(io::Error::other("no disk is mounted there"));
    }
    Space::of(path)
}

#[cfg(any(target_os = "linux", all(unix, test)))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MountStatus {
    /// Whether the underlying filesystem superblock is mounted read-only.
    read_only: bool,
}

/// Whether a disk is mounted at exactly this path, and whether its superblock
/// is read-only. Reads only the kernel's list, because the disk itself may not
/// answer.
#[cfg(any(target_os = "linux", all(unix, test)))]
fn mount_status(list: &[u8], path: &Path) -> Option<MountStatus> {
    struct Mount<'a> {
        id: &'a [u8],
        parent: &'a [u8],
        device: &'a [u8],
        /// The directory of the disk that is shown.
        root: PathBuf,
        at: PathBuf,
        read_only: bool,
    }
    let mounts: Vec<_> = list
        .split(|b| *b == b'\n')
        .filter_map(|line| {
            let mut fields = line.split(|b| *b == b' ');
            let id = fields.next()?;
            let parent = fields.next()?;
            let device = fields.next()?;
            let root = unescape(fields.next()?);
            let at = unescape(fields.next()?);
            let _mount_opts = fields.next()?;
            // Skip optional tagged fields up to the `-` separator.
            fields.find(|&field| field == b"-")?;
            let _fstype = fields.next()?;
            let _source = fields.next()?;
            let super_opts = fields.next()?;
            // Check superblock options rather than per-mount VFS options so
            // systemd's `ProtectSystem=strict` read-only bind doesn't false-positive.
            // Modern ext4 kernels may also mark emergency read-only as `emergency_ro`
            // while leaving `rw` in the superblock options.
            let read_only = super_opts
                .split(|&b| b == b',')
                .any(|opt| opt == b"ro" || opt == b"emergency_ro");
            Some(Mount {
                id,
                parent,
                device,
                root,
                at,
                read_only,
            })
        })
        .collect();
    // systemd's `ProtectHome=read-only` puts `/home` over itself to protect it.
    // That is no disk of its own.
    let itself = |mount: &Mount| {
        mounts.iter().any(|parent| {
            parent.id == mount.parent
                && parent.device == mount.device
                && mount
                    .at
                    .strip_prefix(&parent.at)
                    .is_ok_and(|rest| parent.root.join(rest) == mount.root)
        })
    };
    let visible = |mount: &Mount| {
        if mounts
            .iter()
            .any(|other| other.parent == mount.id && other.at == mount.at)
        {
            return false;
        }
        let mut cur = mount;
        for _ in 0..mounts.len() {
            let Some(parent) = mounts.iter().find(|m| m.id == cur.parent) else {
                return true;
            };
            if parent.id == cur.id {
                return true;
            }
            if mounts.iter().any(|other| {
                other.parent == parent.id && other.id != cur.id && cur.at.starts_with(&other.at)
            }) {
                return false;
            }
            cur = parent;
        }
        false
    };
    let at_path: Vec<&Mount> = mounts.iter().filter(|mount| mount.at == path).collect();
    // Resolve the visible mount via mount ID / parent ID relationships rather
    // than list position, since `mount --move` preserves an earlier list slot
    // and an overmounted ancestor hides its descendants.
    let mut current = at_path.iter().rev().copied().find(|mount| visible(mount))?;
    for _ in 0..mounts.len() {
        if !itself(current) {
            return Some(MountStatus {
                read_only: current.read_only,
            });
        }
        current = at_path.iter().copied().find(|m| m.id == current.parent)?;
    }
    None
}

/// The kernel writes spaces and the like as `\040`.
#[cfg(any(target_os = "linux", all(unix, test)))]
fn unescape(field: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStringExt as _;
    let mut bytes = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some((&first, others)) = rest.split_first() {
        let code = others.get(..3).filter(|_| first == b'\\');
        let code = code.and_then(|code| std::str::from_utf8(code).ok());
        if let Some(byte) = code.and_then(|code| u8::from_str_radix(code, 8).ok()) {
            bytes.push(byte);
            rest = &others[3..];
        } else {
            bytes.push(first);
            rest = others;
        }
    }
    std::ffi::OsString::from_vec(bytes).into()
}

fn disk_outcome(measured: Result<DiskMeasurement>, limits: &Disk) -> (State, String) {
    match measured {
        Ok(measured) => match (measured.space, measured.read_only && !limits.read_only) {
            (Ok(space), _) => attempt(disk(&space, limits, measured.read_only)),
            (Err(err), true) => (State::Fail, format!("mounted read-only ({err:#})")),
            (Err(err), false) => attempt(Err(err)),
        },
        Err(err) => attempt(Err(err)),
    }
}

fn disk(space: &Space, limits: &Disk, read_only: bool) -> Result<(State, String)> {
    ensure!(space.total > 0, "this isn't a disk");
    let percent = space.percent();
    let free = Size(space.free);
    if read_only && !limits.read_only {
        return Ok((
            State::Fail,
            format!("mounted read-only ({percent}% full, {free} free)"),
        ));
    }
    let state = |percent: u8| {
        if percent >= limits.fail_at {
            State::Fail
        } else if percent >= limits.warn_at {
            State::Warn
        } else {
            State::Ok
        }
    };
    // A disk can also run out of files, with space left.
    let files = (100.0 - space.files * 100.0) as u8;
    if state(files) != State::Ok && files > percent {
        return Ok((state(files), format!("{files}% of its files are used")));
    }
    Ok((state(percent), format!("{percent}% full, {free} free")))
}

#[cfg(target_os = "macos")]
fn running(service: &Service, end: Instant) -> Result<(State, String)> {
    let shown = launchctl(end)?;
    Ok(launchd::judge(&service.unit, &launchd::services(&shown)?))
}

#[cfg(target_os = "macos")]
fn failed(limits: &FailedServices, end: Instant) -> Result<(State, String)> {
    let shown = launchctl(end)?;
    let services = launchd::services(&shown)?;
    Ok(list_failed(&launchd::failed(&services), limits))
}

#[cfg(target_os = "macos")]
fn launchctl(end: Instant) -> Result<String> {
    let mut command = Command::new("/bin/launchctl");
    command.args(["print", "system"]);
    output(&mut command, left(end, Duration::from_secs(10))?)
}

#[cfg(windows)]
fn running(service: &Service, end: Instant) -> Result<(State, String)> {
    // Windows answers at once.
    left(end, Duration::ZERO)?;
    scm::check(&service.unit)
}

#[cfg(windows)]
fn failed(limits: &FailedServices, end: Instant) -> Result<(State, String)> {
    left(end, Duration::ZERO)?;
    let names = scm::failed()?;
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    Ok(list_failed(&names, limits))
}

#[cfg(target_os = "linux")]
fn running(service: &Service, end: Instant) -> Result<(State, String)> {
    let unit = &service.unit;
    let property = "--property=LoadState,ActiveState,Result";
    let shown = systemctl(&["show", property, "--", unit], end)?;
    Ok(judge(unit, &shown))
}

#[cfg(any(target_os = "linux", test))]
fn judge(unit: &str, shown: &str) -> (State, String) {
    let value = |name: &str| {
        let line = shown.lines().find_map(|line| line.strip_prefix(name));
        line.and_then(|rest| rest.strip_prefix('=')).unwrap_or("")
    };
    match value("ActiveState") {
        "active" | "reloading" | "refreshing" => (State::Ok, format!("{unit} is running")),
        _ if value("LoadState") == "not-found" => (State::Fail, format!("{unit} doesn't exist")),
        state => {
            let why = match value("Result") {
                "" | "success" => String::new(),
                result => format!(", {result}"),
            };
            (State::Fail, format!("{unit} isn't running ({state}{why})"))
        }
    }
}

#[cfg(target_os = "linux")]
fn failed(
    limits: &FailedServices,
    before: &mut Vec<String>,
    end: Instant,
) -> Result<(State, String)> {
    let form = ["--plain", "--no-legend", "--full"];
    let list = systemctl(
        &[&["list-units", "--state=failed,activating"], &form[..]].concat(),
        end,
    )?;
    let names = still_failed(&list, before);
    let outcome = list_failed(&names, limits);
    *before = names.into_iter().map(str::to_owned).collect();
    Ok(outcome)
}

/// A job that runs again after it failed hasn't worked yet. systemd calls it
/// `activating` until it ends, and no longer `failed`, if it is a `oneshot`.
#[cfg(any(target_os = "linux", test))]
fn still_failed<'a>(list: &'a str, before: &[String]) -> Vec<&'a str> {
    list.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (name, state) = (fields.next()?, fields.nth(1)?);
            let again = state == "activating" && before.iter().any(|known| known == name);
            (state == "failed" || again).then_some(name)
        })
        .collect()
}

fn failed_services(outcome: Result<(State, String)>) -> Check {
    let check = Check::new("failed services", attempt(outcome));
    // Nothing is known to pass by itself if it can't be checked.
    match check.state {
        State::Fail => check.wait(FAILED_WAIT),
        _ => check,
    }
}

fn list_failed(names: &[&str], limits: &FailedServices) -> (State, String) {
    let names: Vec<_> = names
        .iter()
        .copied()
        .filter(|name| !limits.ignore.iter().any(|ignored| ignored == name))
        .collect();
    match names.len() {
        0 => (State::Ok, "none".to_owned()),
        count => {
            let more = match count.saturating_sub(5) {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            let names = names[..count.min(5)].join(", ");
            (State::Fail, format!("failed: {names}{more}"))
        }
    }
}

#[cfg(target_os = "linux")]
fn systemctl(args: &[&str], end: Instant) -> Result<String> {
    let mut command = Command::new("systemctl");
    command.args(args).arg("--no-pager").env("LC_ALL", "C");
    output(&mut command, left(end, Duration::from_secs(10))?)
}

#[cfg(unix)]
fn output(command: &mut Command, limit: Duration) -> Result<String> {
    capture(command, limit, true).map(|(text, _)| text)
}

#[cfg(unix)]
fn capture(command: &mut Command, limit: Duration, show_errors: bool) -> Result<(String, String)> {
    let name = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("can't start {name}"))?;
    // Read meanwhile, or the program would wait once the pipe is full.
    let text = read(child.stdout.take().expect("it is piped"));
    let errors = read(child.stderr.take().expect("it is piped"));
    let (text, errors) = match (text, errors) {
        (Ok(text), Ok(errors)) => (text, errors),
        (Err(error), _) | (_, Err(error)) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error.into());
        }
    };
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{name} took longer than {} seconds", limit.as_secs());
        }
        thread::sleep(Duration::from_millis(20));
    };
    let join = |text: thread::JoinHandle<String>| text.join().unwrap_or_default();
    if !status.success() {
        if !show_errors {
            bail!("{name} failed with {status}");
        }
        let errors = join(errors);
        let why = errors.lines().rfind(|line| !line.trim().is_empty());
        bail!("{name} failed: {}", why.unwrap_or(&status.to_string()));
    }
    Ok((join(text), join(errors)))
}

#[cfg(unix)]
fn read(mut pipe: impl io::Read + Send + 'static) -> io::Result<thread::JoinHandle<String>> {
    small_thread().spawn(move || {
        let mut text = Vec::new();
        let _ = pipe.read_to_end(&mut text);
        String::from_utf8_lossy(&text).into_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const GIB: u64 = 1 << 30;

    /// It is always there.
    const DISK: &str = if cfg!(target_os = "macos") {
        "/System/Volumes/Data"
    } else if cfg!(windows) {
        r"C:\"
    } else {
        "/"
    };

    fn check_memory(available: u64, kills: Result<Count, String>) -> Check {
        let limits = Memory {
            warn_below: Some(Size(8 * GIB)),
        };
        let now = machine::Memory {
            total: 64 * GIB,
            available: available * GIB,
        };
        memory(&limits, Some(now), kills, Some(false))
    }

    fn count(machine: usize, limit: usize) -> Result<Count, String> {
        Ok(Count { machine, limit })
    }

    #[test]
    fn memory_fails_only_when_the_machine_ran_out() {
        assert_eq!(check_memory(20, count(0, 0)).state, State::Ok);
        assert_eq!(check_memory(7, count(0, 0)).state, State::Warn);
        let limit = check_memory(20, count(0, 2));
        assert_eq!(limit.state, State::Ok);
        assert!(limit.text.contains("2 programs reached"), "{}", limit.text);
        // Memory is free again right after a kill.
        let failed = check_memory(60, count(1, 0));
        assert_eq!(failed.state, State::Fail);
        assert!(failed.certain && failed.text.contains("killed 1 program."));
    }

    #[test]
    fn memory_fails_when_the_system_says_that_it_runs_out() {
        let now = machine::Memory {
            total: 16 * GIB,
            available: GIB,
        };
        let check = |critical| memory(&Memory::default(), Some(now), count(0, 0), critical);
        assert_eq!(check(Some(true)).state, State::Fail);
        assert_eq!(check(Some(false)).state, State::Ok);
        assert_eq!(check(None).state, State::Warn);
        let unread = memory(&Memory::default(), None, count(0, 0), Some(true));
        assert_eq!(unread.state, State::Fail);
    }

    #[test]
    fn the_numbers_are_those_that_the_checks_used() {
        let config = format!(
            "send_to = \"https://report.example.com\"\nmachine = \"oak\"\n\
             [disk.'{DISK}']\n[disk.\"/does/not/exist\"]"
        );
        let mut checks = Checks::new(Config::parse(&config).unwrap());
        let Outcome { checks, figures } = checks.all();
        assert_eq!(checks.len(), 2);
        let [only] = &figures.disks[..] else {
            panic!("{figures:?}")
        };
        assert_eq!(only.path, DISK);
        assert!(only.free <= only.total && only.percent <= 100);
        assert!(figures.threads > 0 && figures.memory.is_some());
    }

    #[test]
    fn only_what_often_passes_by_itself_waits() {
        assert_eq!(check_memory(7, count(0, 0)).wait, Some(MEMORY_WAIT));
        assert_eq!(check_memory(20, count(0, 0)).wait, None);
        assert_eq!(check_memory(7, count(1, 0)).wait, None);
        assert_eq!(check_memory(7, Err("no right".to_owned())).wait, None);
        let failed = failed_services(Ok((State::Fail, "failed: a.service".to_owned())));
        assert_eq!(failed.wait, Some(FAILED_WAIT));
        let unknown = failed_services(Err(jdx_err::err!("no answer")));
        assert_eq!((unknown.state, unknown.wait), (State::Warn, None));
    }

    #[test]
    fn a_job_that_runs_again_after_it_failed_still_counts() {
        let failed = "pull.service loaded failed failed Pull\n";
        let again = "pull.service loaded activating start Pull\n\
                     other.service loaded activating start Other\n";
        let before = ["pull.service".to_owned()];
        assert_eq!(still_failed(failed, &[]), ["pull.service"]);
        // For as long as it runs.
        let mut known = before.to_vec();
        for _ in 0..30 {
            let names = still_failed(again, &known);
            known = names.into_iter().map(str::to_owned).collect();
            assert_eq!(known, before);
        }
        assert!(still_failed(again, &[]).is_empty());
        assert!(still_failed("", &before).is_empty());
    }

    #[test]
    fn a_kill_is_reported_without_the_numbers() {
        let failed = memory(&Memory::default(), None, count(2, 0), Some(false));
        assert_eq!(failed.state, State::Fail);
        assert!(failed.certain && failed.text.contains("killed 2 programs. `journalctl"));
        let unknown = memory(&Memory::default(), None, count(0, 0), Some(false));
        assert_eq!(unknown.state, State::Warn);
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(20)
    }

    #[test]
    fn all_checks_together_have_a_limit() {
        let second = Duration::from_secs(1);
        assert_eq!(left(soon(), second).unwrap(), second);
        assert!(left(soon(), second * 60).unwrap() <= second * 20);
        let service = Service {
            unit: "a.service".to_owned(),
            hint: None,
        };
        let late = running(&service, Instant::now()).unwrap_err();
        assert!(late.to_string().contains("took too long"));
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_without_its_disk_is_no_disk() {
        let list = b"20 1 8:1 / / ro,relatime shared:1 - ext4 /dev/a rw,errors=remount-ro\n\
            21 20 8:2 / /data\\040two rw - ext4 /dev/b rw\n\
            22 20 8:1 /home /home ro - ext4 /dev/a rw\n\
            23 20 8:1 /@srv /srv rw - btrfs /dev/a rw\n\
            24 20 8:3 / /broken ro,relatime shared:2 - ext4 /dev/c ro,errors=remount-ro\n\
            27 20 8:6 / /emergency rw,relatime shared:3 - ext4 /dev/f rw,emergency_ro\n\
            25 26 8:4 / /moved ro - ext4 /dev/d ro\n\
            26 20 8:5 / /moved rw - ext4 /dev/e rw\n\
            28 20 8:7 / /binddisk rw - ext4 /dev/g rw\n\
            29 28 8:7 / /binddisk ro - ext4 /dev/g rw\n\
            30 32 8:8 / /over/logs rw - ext4 /dev/h rw\n\
            31 20 8:9 / /over rw - ext4 /dev/i rw\n\
            32 31 8:10 / /over rw - ext4 /dev/j rw\n\
            33 31 8:11 / /over/logs ro - ext4 /dev/k ro\n\
            34 20 8:12 / /shadow/logs ro - ext4 /dev/l ro\n\
            35 20 8:13 / /shadow rw - ext4 /dev/m rw\n";
        let status = |path: &str| mount_status(list, Path::new(path));
        // ProtectSystem=strict makes per-mount VFS options `ro`, while the superblock stays `rw`.
        assert_eq!(status("/"), Some(MountStatus { read_only: false }));
        assert_eq!(status("/data two"), Some(MountStatus { read_only: false }));
        assert_eq!(status("/data two/"), Some(MountStatus { read_only: false }));
        assert_eq!(status("/data"), None);
        assert_eq!(status("/mnt"), None);
        // Only made read-only, and another part of the same disk.
        assert_eq!(status("/home"), None);
        assert_eq!(status("/srv"), Some(MountStatus { read_only: false }));
        // Kernel superblock remount-ro and ext4 emergency_ro are both detected.
        assert_eq!(status("/broken"), Some(MountStatus { read_only: true }));
        assert_eq!(status("/emergency"), Some(MountStatus { read_only: true }));
        // Moved mount (25, parent 26) wins even when listed before the mount it covers (26).
        assert_eq!(status("/moved"), Some(MountStatus { read_only: true }));
        // Self-bind over a real disk resolves down to the underlying disk mount.
        assert_eq!(status("/binddisk"), Some(MountStatus { read_only: false }));
        // Visible /over/logs (30, parent 32) wins over hidden /over/logs (33, under overmounted 31).
        assert_eq!(status("/over/logs"), Some(MountStatus { read_only: false }));
        // Mount at /shadow/logs (34) is hidden by intermediate ancestor /shadow (35) on same parent.
        assert_eq!(status("/shadow/logs"), None);
    }

    #[test]
    fn what_cannot_be_checked_is_not_fine() {
        assert_eq!(check_memory(20, Err("no".into())).state, State::Warn);
        let measured = Disks::default().space(Path::new("/does/not/exist"), soon());
        let (state, text) = disk_outcome(measured, &limits(85, 92));
        assert_eq!(state, State::Warn);
        assert!(text.contains("can't be checked"), "{text}");
        // Read-only failure is preserved even when measuring space fails.
        let ro_err = Ok(DiskMeasurement {
            space: Err(jdx_err::err!("the disk doesn't answer")),
            read_only: true,
        });
        let (ro_state, ro_text) = disk_outcome(ro_err, &limits(85, 92));
        assert_eq!(ro_state, State::Fail);
        assert!(ro_text.contains("mounted read-only") && ro_text.contains("doesn't answer"));
    }

    fn limits(warn_at: u8, fail_at: u8) -> Disk {
        Disk {
            warn_at,
            fail_at,
            read_only: false,
            hint: None,
        }
    }

    #[test]
    fn a_disk_is_compared_with_its_limits() {
        let measured = Disks::default().space(Path::new(DISK), soon()).unwrap();
        let space = measured.space.unwrap();
        let state = |warn, fail| disk(&space, &limits(warn, fail), false).unwrap().0;
        assert_eq!(state(0, 0), State::Fail);
        assert_eq!(state(0, 100), State::Warn);
        // Read-only superblock fails unless explicitly allowed (using fixed space
        // so the test is independent of host disk utilization).
        let synthetic = Space {
            free: 50 * GIB,
            used: 50 * GIB,
            total: 100 * GIB,
            files: 1.0,
        };
        let (ro_state, ro_text) = disk(&synthetic, &limits(85, 92), true).unwrap();
        assert_eq!(ro_state, State::Fail);
        assert!(ro_text.starts_with("mounted read-only ("), "{ro_text}");
        let allowed = Disk {
            read_only: true,
            ..limits(85, 92)
        };
        assert_eq!(disk(&synthetic, &allowed, true).unwrap().0, State::Ok);
    }

    #[test]
    fn a_disk_that_hangs_is_asked_only_once() {
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        fn slow(_: &Path) -> io::Result<Space> {
            ASKED.fetch_add(1, Ordering::Relaxed);
            thread::sleep(Duration::from_millis(300));
            Space::of(Path::new("/"))
        }
        let mut disks = Disks::default();
        let mut ask = |limit| disks.ask(Path::new("/slow"), Duration::from_millis(limit), slow);
        assert!(ask(1).unwrap_err().to_string().contains("doesn't answer"));
        assert!(ask(1).is_err());
        assert!(ask(20_000).is_ok());
        assert_eq!(ASKED.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_hint_is_only_for_trouble() {
        let hint = Some("look there".to_owned());
        let text = |state| {
            let check = Check::new("disk", (state, "90% full".to_owned()));
            check.hint(hint.as_ref()).text
        };
        assert_eq!(text(State::Ok), "90% full");
        assert_eq!(text(State::Warn), "90% full. look there");
    }

    #[cfg(unix)]
    #[test]
    fn worker_jobs_counts_only_locked_tickets_without_modifying_files() {
        use std::fs::{self, File};
        let dir = tempfile::tempdir().unwrap();
        let queue = dir.path().join("queue");
        fs::create_dir(&queue).unwrap();

        let make = |name: &str, body: &str, locked: bool| -> Option<File> {
            let path = queue.join(name);
            fs::write(&path, body).unwrap();
            if !locked {
                return None;
            }
            let file = File::options().read(true).write(true).open(&path).unwrap();
            file.lock().unwrap();
            Some(file)
        };
        let _r1 = make(
            "00000000000000000001-aa",
            "running                    0",
            true,
        );
        let _r2 = make(
            "00000000000000000002-bb",
            "running                    0",
            true,
        );
        let _w1 = make(
            "00000000000000000003-cc",
            "waiting                    0",
            true,
        );
        _w1.as_ref()
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(125))
            .unwrap();
        let _e1 = make(
            "00000000000000000004-dd",
            "ended                      0",
            true,
        );
        let stale = queue.join("00000000000000000005-ee");
        fs::write(&stale, "running                    0").unwrap();
        fs::write(queue.join("not-a-ticket"), "running").unwrap();
        std::os::unix::fs::symlink(
            queue.join("00000000000000000001-aa"),
            queue.join("00000000000000000006-sym"),
        )
        .unwrap();
        let fifo = queue.join("00000000000000000007-fifo");
        let fifo_c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `fifo_c` is a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);

        let jobs = scan_worker_jobs(dir.path(), Some(4)).unwrap();
        assert_eq!((jobs.running, jobs.queued, jobs.slots), (2, 1, Some(4)));
        assert!(jobs.oldest_wait_s.unwrap() >= 125);
        // Strictly read-only: stale ticket was not removed.
        assert!(stale.exists());

        // Missing queue/ inside an existing worker dir counts as 0/0.
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            scan_worker_jobs(empty.path(), None),
            Some(JobFigures {
                running: 0,
                queued: 0,
                oldest_wait_s: None,
                slots: None,
            })
        );
        // Non-existent worker dir returns None.
        assert_eq!(scan_worker_jobs(&dir.path().join("missing"), None), None);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_worker_ticket_returns_none() {
        use std::fs::{self, File};
        use std::os::unix::fs::PermissionsExt as _;
        // SAFETY: `geteuid` takes no arguments and has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let queue = dir.path().join("queue");
        fs::create_dir(&queue).unwrap();
        let path = queue.join("00000000000000000001-aa");
        fs::write(&path, "running                    0").unwrap();
        let file = File::options().read(true).write(true).open(&path).unwrap();
        file.lock().unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        let result = scan_worker_jobs(dir.path(), Some(4));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        drop(file);
        assert_eq!(result, None);
    }

    #[cfg(unix)]
    #[test]
    fn a_worker_queue_that_hangs_is_scanned_only_once() {
        static SCANNED: AtomicUsize = AtomicUsize::new(0);
        fn slow(_: &Path, slots: Option<u32>) -> Option<JobFigures> {
            SCANNED.fetch_add(1, Ordering::Relaxed);
            thread::sleep(Duration::from_millis(300));
            Some(JobFigures {
                running: 1,
                queued: 0,
                oldest_wait_s: None,
                slots,
            })
        }
        let worker = Worker {
            dir: PathBuf::from("/slow"),
            max_jobs: Some(2),
        };
        let mut jobs = WorkerJobs::default();
        assert_eq!(jobs.ask(&worker, Duration::from_millis(1), slow), None);
        assert_eq!(jobs.ask(&worker, Duration::from_millis(1), slow), None);
        assert_eq!(
            jobs.ask(&worker, Duration::from_secs(20), slow),
            Some(JobFigures {
                running: 1,
                queued: 0,
                oldest_wait_s: None,
                slots: Some(2),
            })
        );
        assert_eq!(SCANNED.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn only_a_running_service_is_fine() {
        let judge = |load, active, result| {
            let shown = format!("LoadState={load}\nActiveState={active}\nResult={result}\n");
            judge("a.service", &shown)
        };
        assert_eq!(judge("loaded", "active", "success").0, State::Ok);
        let (state, text) = judge("loaded", "failed", "oom-kill");
        assert_eq!(state, State::Fail);
        assert_eq!(text, "a.service isn't running (failed, oom-kill)");
        assert_eq!(judge("loaded", "inactive", "success").0, State::Fail);
        assert_eq!(judge("loaded", "activating", "success").0, State::Fail);
        assert!(
            judge("not-found", "inactive", "success")
                .1
                .contains("doesn't exist")
        );
        assert_eq!(super::judge("a.service", "").0, State::Fail);
    }

    #[cfg(windows)]
    #[test]
    fn a_disk_can_be_written_in_several_ways() {
        for path in ["C:", "c:\\", "C:/"] {
            assert!(measure(Path::new(path)).is_ok(), "{path}");
        }
        for path in ["C:\\Windows", "C:\\no\\such"] {
            let error = measure(Path::new(path)).unwrap_err().to_string();
            assert!(error.contains("no disk is mounted"), "{error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_hangs_is_given_up() {
        let start = Instant::now();
        let error = output(Command::new("sleep").arg("60"), Duration::from_millis(50));
        assert!(error.is_err());
        assert!(start.elapsed() < Duration::from_secs(20));
        let mut fails = Command::new("sh");
        fails.args(["-c", "echo out; echo first >&2; echo why >&2; exit 3"]);
        let error = output(&mut fails, Duration::from_secs(20)).unwrap_err();
        assert_eq!(error.to_string(), "sh failed: why");
        // More than fits in a pipe.
        let mut long = Command::new("head");
        long.args(["-c", "300000", "/dev/zero"]);
        let long = output(&mut long, Duration::from_secs(20)).unwrap();
        assert_eq!(long.len(), 300_000);
        let hello = output(Command::new("echo").arg("hi"), Duration::from_secs(20));
        assert_eq!(hello.unwrap(), "hi\n");
    }
}
