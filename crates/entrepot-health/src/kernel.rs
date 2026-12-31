//! Programs that the kernel killed because memory ran out, from its log.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::time::Duration;

/// A kill counts for this long, and longer if it couldn't be reported yet.
const RECENT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reason {
    /// The whole machine had none left.
    Machine,
    /// A service or container reached a limit of its own.
    Limit,
}

#[derive(Debug)]
struct Kill {
    /// Since the machine started, by the clock of `log_time`.
    at: Duration,
    reason: Reason,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Count {
    pub machine: usize,
    pub limit: usize,
}

#[derive(Debug)]
pub struct Kills {
    log: File,
    kills: VecDeque<Kill>,
    /// How many of them no accepted report contained.
    new: usize,
    /// The log was read to its end once, so what comes now has just happened.
    caught_up: bool,
}

impl Kills {
    pub fn open() -> io::Result<Self> {
        let log = File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open("/dev/kmsg")?;
        Ok(Self {
            log,
            kills: VecDeque::new(),
            new: 0,
            caught_up: false,
        })
    }

    pub fn count(&mut self) -> io::Result<Count> {
        let now = log_time()?;
        // The kernel returns one record at a time, and none is longer.
        let mut record = [0; 8192];
        loop {
            match self.log.read(&mut record) {
                Ok(0) => break,
                Ok(length) => self.add(&String::from_utf8_lossy(&record[..length]), now),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                // Older records were overwritten. The next read goes on after them.
                Err(e) if e.raw_os_error() == Some(libc::EPIPE) => {}
                Err(e) => return Err(e),
            }
        }
        self.caught_up = true;
        Ok(self.recent(now))
    }

    fn add(&mut self, record: &str, now: Duration) {
        let Some(mut kill) = parse(record) else {
            return;
        };
        if self.caught_up {
            // The time in the log can be minutes off after months.
            kill.at = now;
        } else if kill.at + RECENT <= now {
            // Those from before this process started are found again each time.
            return;
        }
        self.kills.push_back(kill);
        self.new += 1;
    }

    fn recent(&mut self, now: Duration) -> Count {
        while self.kills.len() > self.new
            && self
                .kills
                .front()
                .is_some_and(|kill| kill.at + RECENT <= now)
        {
            self.kills.pop_front();
        }
        let count = |reason| self.kills.iter().filter(|k| k.reason == reason).count();
        Count {
            machine: count(Reason::Machine),
            limit: count(Reason::Limit),
        }
    }

    /// All that were counted are known now.
    pub fn reported(&mut self) {
        self.new = 0;
    }
}

/// A record is `<priority>,<number>,<microseconds>,<flags>;<text>`.
fn parse(record: &str) -> Option<Kill> {
    let (head, text) = record.split_once(';')?;
    let mut head = head.split(',');
    // Programs can write to this log too. Their records have another facility.
    let priority: u32 = head.next()?.parse().ok()?;
    if priority >> 3 != 0 {
        return None;
    }
    let at = Duration::from_micros(head.nth(1)?.parse().ok()?);
    let mut parts = text.lines().next()?.strip_prefix("oom-kill:")?.split(',');
    let reason = if parts.any(|part| part == "global_oom") {
        Reason::Machine
    } else {
        Reason::Limit
    };
    Some(Kill { at, reason })
}

/// The clock closest to the one in the kernel's log. Neither is corrected by the
/// time from the network, which adds up to minutes in a year.
fn log_time() -> io::Result<Duration> {
    since_start(libc::CLOCK_MONOTONIC_RAW)
}

fn since_start(clock: libc::clockid_t) -> io::Result<Duration> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is writable for the call.
    if unsafe { libc::clock_gettime(clock, &raw mut time) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Duration::new(time.tv_sec as u64, time.tv_nsec as u32))
}

/// How long this machine has been up, without the time that it slept.
pub fn uptime() -> Duration {
    since_start(libc::CLOCK_MONOTONIC).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MACHINE: &str = "6,2101,600000000,-;oom-kill:constraint=CONSTRAINT_NONE,nodemask=(null),cpuset=user.slice,mems_allowed=0,global_oom,task_memcg=/a.slice,task=cc,pid=7,uid=1000\n";
    const LIMIT: &str = "6,2102,600000000,-;oom-kill:constraint=CONSTRAINT_MEMCG,nodemask=(null),cpuset=/,mems_allowed=0,oom_memcg=/a.slice,task_memcg=/a.slice,task=cc,pid=8,uid=1000\n";

    fn kills() -> Kills {
        Kills {
            log: File::open("/dev/null").unwrap(),
            kills: VecDeque::new(),
            new: 0,
            caught_up: false,
        }
    }

    fn at(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn tells_why_a_program_was_killed() {
        assert_eq!(parse(MACHINE).unwrap().reason, Reason::Machine);
        assert_eq!(parse(MACHINE).unwrap().at, at(600));
        assert_eq!(parse(LIMIT).unwrap().reason, Reason::Limit);
        assert!(parse("6,1,2,-;Out of memory: Killed process 7 (cc)").is_none());
        // A program wrote this one.
        assert!(parse(&MACHINE.replacen('6', "14", 1)).is_none());
    }

    #[test]
    fn a_kill_counts_until_it_was_reported_and_is_old() {
        let mut kills = kills();
        kills.add(MACHINE, at(601));
        kills.add(LIMIT, at(601));
        let both = Count {
            machine: 1,
            limit: 1,
        };
        assert_eq!(kills.recent(at(601)), both);
        // Nobody knows about them yet.
        assert_eq!(kills.recent(at(9000)), both);
        kills.reported();
        assert_eq!(kills.recent(at(1100)), both);
        assert_eq!(kills.recent(at(1200)), Count::default());
    }

    #[test]
    fn a_new_kill_counts_whatever_time_the_log_gives() {
        let mut kills = kills();
        kills.count().unwrap();
        kills.add(MACHINE, at(5000));
        assert_eq!(kills.recent(at(5000)).machine, 1);
        kills.reported();
        assert_eq!(kills.recent(at(5599)).machine, 1);
        assert_eq!(kills.recent(at(5600)).machine, 0);
    }

    #[test]
    fn old_kills_are_not_news_after_a_start() {
        let mut kills = kills();
        kills.add(MACHINE, at(1300));
        assert_eq!(kills.recent(at(1300)), Count::default());
    }
}
