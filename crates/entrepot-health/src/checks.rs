//! The checks themselves. One that can't be carried out is a warning, never fine.

use crate::config::{Config, Disk, FailedServices, Memory, Service};
use crate::kernel::{Count, Kills};
use entrepot_core::size::Size;
use entrepot_worker::disk::Space;
use entrepot_worker::machine;
use jdx_err::{Context as _, Result, bail, ensure};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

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

#[derive(Debug, Serialize)]
pub struct Check {
    pub name: String,
    pub state: State,
    /// One sentence without a full stop, for a mail.
    pub text: String,
    /// It has happened, so nobody has to look a second time.
    pub certain: bool,
}

impl Check {
    fn new(name: impl Into<String>, (state, text): (State, String)) -> Self {
        Self {
            name: name.into(),
            state,
            text,
            certain: false,
        }
    }

    fn hint(mut self, hint: Option<&String>) -> Self {
        if let Some(hint) = hint.filter(|_| self.state != State::Ok) {
            self.text = format!("{}. {hint}", self.text);
        }
        self
    }
}

pub struct Checks {
    config: Config,
    disks: Disks,
    kills: Result<Kills, String>,
}

impl Checks {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            disks: Disks::default(),
            kills: Kills::open().map_err(|e| e.to_string()),
        }
    }

    pub fn all(&mut self) -> Vec<Check> {
        let mut all = Vec::new();
        if let Some(limits) = &self.config.memory {
            let kills = match &mut self.kills {
                Ok(kills) => kills.count().map_err(|e| e.to_string()),
                Err(error) => Err(error.clone()),
            };
            all.push(memory(limits, machine::memory(), kills));
        }
        for (path, limits) in &self.config.disk {
            let name = format!("disk {}", path.display());
            let outcome = attempt(
                self.disks
                    .space(path)
                    .and_then(|space| disk(&space, limits)),
            );
            all.push(Check::new(name, outcome).hint(limits.hint.as_ref()));
        }
        for (name, service) in &self.config.service {
            let outcome = attempt(running(service));
            let name = format!("service {name}");
            all.push(Check::new(name, outcome).hint(service.hint.as_ref()));
        }
        if let Some(limits) = &self.config.failed_services {
            all.push(Check::new("failed services", attempt(failed(limits))));
        }
        all
    }

    /// The last outcome has arrived.
    pub fn reported(&mut self) {
        if let Ok(kills) = &mut self.kills {
            kills.reported();
        }
    }
}

fn attempt(outcome: Result<(State, String)>) -> (State, String) {
    outcome.unwrap_or_else(|e| (State::Warn, format!("this can't be checked: {e:#}")))
}

fn memory(limits: &Memory, memory: Option<machine::Memory>, kills: Result<Count, String>) -> Check {
    let name = "memory";
    let Some(memory) = memory else {
        return Check::new(name, (State::Warn, "this can't be checked".to_owned()));
    };
    let available = format!(
        "{} of {} are available",
        Size(memory.available),
        Size(memory.total)
    );
    let count = match kills {
        Ok(count) => count,
        Err(error) => {
            let text = format!("the kernel's log can't be read: {error}. {available}");
            return Check::new(name, (State::Warn, text));
        }
    };
    if count.machine > 0 {
        let killed = programs(count.machine);
        let text = format!(
            "no memory was left, and the kernel killed {killed}. Now {available}. \
             `journalctl -k -g oom-kill` shows which"
        );
        return Check {
            certain: true,
            ..Check::new(name, (State::Fail, text))
        };
    }
    let low = |limit: Size| memory.available < limit.0;
    if limits.warn_below.is_some_and(low) {
        return Check::new(name, (State::Warn, format!("only {available}")));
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

/// Disks that were asked for their space and haven't answered.
#[derive(Default)]
struct Disks(BTreeMap<PathBuf, Receiver<io::Result<Space>>>);

impl Disks {
    fn space(&mut self, path: &Path) -> Result<Space> {
        self.ask(path, Duration::from_secs(5), Space::of)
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

fn disk(space: &Space, limits: &Disk) -> Result<(State, String)> {
    ensure!(space.total > 0, "this isn't a disk");
    let percent = space.percent();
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
    let free = Size(space.free);
    Ok((state(percent), format!("{percent}% full, {free} free")))
}

fn running(service: &Service) -> Result<(State, String)> {
    let unit = &service.unit;
    let shown = systemctl(&[
        "show",
        "--property=LoadState,ActiveState,Result",
        "--",
        unit,
    ])?;
    Ok(judge(unit, &shown))
}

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

fn failed(limits: &FailedServices) -> Result<(State, String)> {
    let list = systemctl(&[
        "list-units",
        "--state=failed",
        "--plain",
        "--no-legend",
        "--full",
    ])?;
    let names: Vec<_> = list
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|name| !limits.ignore.iter().any(|ignored| ignored == name))
        .collect();
    Ok(match names.len() {
        0 => (State::Ok, "none".to_owned()),
        count => {
            let more = match count.saturating_sub(5) {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            let names = names[..count.min(5)].join(", ");
            (State::Fail, format!("failed: {names}{more}"))
        }
    })
}

fn systemctl(args: &[&str]) -> Result<String> {
    let mut command = Command::new("systemctl");
    command.args(args).arg("--no-pager").env("LC_ALL", "C");
    output(&mut command, Duration::from_secs(10))
}

fn output(command: &mut Command, limit: Duration) -> Result<String> {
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
        let errors = join(errors);
        let why = errors.lines().rfind(|line| !line.trim().is_empty());
        bail!("{name} failed: {}", why.unwrap_or(&status.to_string()));
    }
    Ok(join(text))
}

fn read(mut pipe: impl Read + Send + 'static) -> io::Result<thread::JoinHandle<String>> {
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

    fn check_memory(available: u64, kills: Result<Count, String>) -> Check {
        let limits = Memory {
            warn_below: Some(Size(8 * GIB)),
        };
        let now = machine::Memory {
            total: 64 * GIB,
            available: available * GIB,
        };
        memory(&limits, Some(now), kills)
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
    fn what_cannot_be_checked_is_not_fine() {
        assert_eq!(check_memory(20, Err("no".into())).state, State::Warn);
        let space = Disks::default().space(Path::new("/does/not/exist"));
        let (state, text) = attempt(space.and_then(|space| disk(&space, &limits(85, 92))));
        assert_eq!(state, State::Warn);
        assert!(text.contains("can't be checked"), "{text}");
    }

    fn limits(warn_at: u8, fail_at: u8) -> Disk {
        Disk {
            warn_at,
            fail_at,
            hint: None,
        }
    }

    #[test]
    fn a_disk_is_compared_with_its_limits() {
        let space = Disks::default().space(Path::new("/")).unwrap();
        let state = |warn, fail| disk(&space, &limits(warn, fail)).unwrap().0;
        assert_eq!(state(0, 0), State::Fail);
        assert_eq!(state(0, 100), State::Warn);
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
