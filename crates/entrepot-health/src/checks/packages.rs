//! Only the account responsible for bootstrap should load its configuration.
use super::{Check, State};
use serde::Deserialize;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "lowercase", deny_unknown_fields)]
enum Scan {
    Failed {},
    Unsupported {},
    Counts {
        current: u32,
        outdated: u32,
        held: u32,
        unknown: u32,
        error: u32,
        skipped: u32,
    },
}

#[derive(Default)]
pub(super) struct Reader(Option<Receiver<Check>>);

impl Reader {
    pub(super) fn check(&mut self, path: &Path, end: Instant) -> Check {
        self.ask(path, end).unwrap_or_else(|| {
            Check::new(
                "bootstrap packages",
                (State::Warn, "cannot read scan in time".into()),
            )
        })
    }

    fn ask(&mut self, path: &Path, end: Instant) -> Option<Check> {
        // A hung mount must neither stop reports nor accumulate threads.
        // Discard late answers since the file may have changed or expired.
        if let Some(pending) = &self.0
            && matches!(pending.try_recv(), Err(TryRecvError::Empty))
        {
            return None;
        }
        let limit = super::left(end, Duration::from_secs(2)).ok()?;
        let (send, reply) = mpsc::channel();
        let path = path.to_owned();
        super::small_thread()
            .spawn(move || {
                let _ = send.send(check(&path));
            })
            .ok()?;
        match reply.recv_timeout(limit) {
            Ok(result) => Some(result),
            Err(RecvTimeoutError::Timeout) => {
                self.0 = Some(reply);
                None
            }
            Err(RecvTimeoutError::Disconnected) => None,
        }
    }
}

fn check(path: &Path) -> Check {
    Check::new(
        "bootstrap packages",
        read(path, SystemTime::now())
            .unwrap_or_else(|| (State::Warn, "missing or invalid scan".into())),
    )
}

fn read(path: &Path, now: SystemTime) -> Option<(State, String)> {
    let mut options = File::options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.read(true).open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 1024 {
        return None;
    }
    let age = now.duration_since(meta.modified().ok()?).ok()?;
    if age.as_secs() >= 3 * 3600 {
        return Some((State::Warn, "stale scan (at least 3 hours old)".into()));
    }
    let mut bytes = Vec::new();
    file.take(1025).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 1024 {
        return None;
    }
    Some(match serde_json::from_slice(&bytes).ok()? {
        Scan::Failed {} => (State::Warn, "scan failed".into()),
        Scan::Unsupported {} => (State::Warn, "scan unsupported".into()),
        Scan::Counts {
            current: 0,
            outdated: 0,
            held: 0,
            unknown: 0,
            error: 0,
            skipped: 0,
        } => (State::Warn, "no installed packages reported".into()),
        Scan::Counts {
            current,
            outdated,
            held,
            unknown,
            error,
            skipped,
        } => {
            // Available upgrades already have their own optional OS warning.
            let state = if error > 0 || skipped > 0 || unknown > 0 {
                State::Warn
            } else {
                State::Ok
            };
            (
                state,
                format!(
                    "local index: {current} current, {outdated} outdated, {held} held, {unknown} unknown, {error} errors, {skipped} managers skipped"
                ),
            )
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_pending_read_prevents_another() {
        let (send, pending) = mpsc::channel();
        let mut reader = Reader(Some(pending));
        let path = Path::new("missing");
        let end = Instant::now() + Duration::from_secs(5);
        assert!(reader.ask(path, end).is_none());
        send.send(Check::new("late", (State::Ok, String::new())))
            .unwrap();
        assert_eq!(reader.check(path, end).state, State::Warn);
    }

    #[test]
    fn coverage_and_freshness() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("summary");
        let counts = r#"{"status":"counts","current":1,"outdated":2,"held":3,"unknown":0,"error":0,"skipped":0}"#;
        fs::write(&path, counts).unwrap();
        let result = check(&path);
        assert_eq!(result.state, State::Ok);
        assert!(result.text.contains("2 outdated, 3 held"));
        let stamp = fs::metadata(&path).unwrap().modified().unwrap();
        let stale = read(&path, stamp + Duration::from_secs(10800)).unwrap();
        assert_eq!(stale.0, State::Warn);
        assert!(stale.1.contains("stale"));
        for body in [
            counts.replace('0', "1"),
            counts.replace(['1', '2', '3'], "0"),
            r#"{"status":"failed"}"#.into(),
            r#"{"status":"unsupported"}"#.into(),
            r#"{"status":"counts","reason":"private"}"#.into(),
        ] {
            fs::write(&path, body).unwrap();
            let result = check(&path);
            assert_eq!(result.state, State::Warn);
            assert!(!result.text.contains("private"));
        }
    }
}
