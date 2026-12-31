//! Checks this machine and reports the outcome, once a minute.
//!
//! It only sends. Whatever comes back is a refusal to print or nothing, and
//! never something to do.

mod checks;
mod config;
mod kernel;
mod key;
mod report;

pub use checks::State;

use checks::Checks;
use config::Config;
use jdx_err::{Result, bail};
use key::Key;
use report::Sender;
use std::fmt;
use std::io::{self, Write as _};
use std::path::Path;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(60);
const AGAIN: Duration = Duration::from_secs(15);

/// Check and report until the process is stopped.
pub fn run(config: &Path) -> Result<()> {
    if !cfg!(target_os = "linux") {
        bail!("health checks only work on Linux so far");
    }
    let config = Config::load(config)?;
    let key = Key::load(config.key.as_deref())?;
    stay_in_memory();
    let sender = Sender::new(&config, key);
    let mut checks = Checks::new(config);
    let mut before: Option<Result<(), String>> = None;
    loop {
        let start = Instant::now();
        let outcome = checks.all();
        let sent = sender.send(&outcome).map_err(|e| format!("{e:#}"));
        // Only news, or the log would grow by a line each minute.
        if before.as_ref() != Some(&sent) {
            match &sent {
                Ok(()) => log(format_args!("reports are accepted")),
                Err(error) => log(format_args!("the report wasn't accepted: {error}")),
            }
        }
        let wait = if sent.is_ok() {
            checks.reported();
            EVERY
        } else {
            AGAIN
        };
        before = Some(sent);
        std::thread::sleep(wait.saturating_sub(start.elapsed()));
    }
}

/// Check once and print the outcome. Returns whether all is fine.
pub fn check(config: &Path) -> Result<bool> {
    let outcome = Checks::new(Config::load(config)?).all();
    let mut out = io::stdout().lock();
    for check in &outcome {
        writeln!(
            out,
            "{:<8} {}: {}",
            check.state.to_string(),
            check.name,
            check.text
        )?;
    }
    Ok(outcome.iter().all(|check| check.state == State::Ok))
}

/// Make a key: the secret half for `out`, and the public one for `public`.
pub fn new_key(out: &mut dyn io::Write, public: &mut dyn io::Write) -> Result<()> {
    let (secret, key) = Key::generate()?;
    writeln!(out, "{secret}")?;
    writeln!(public, "{}", key.public())?;
    Ok(())
}

fn log(message: fmt::Arguments) {
    // Nothing can be done about a closed log.
    let _ = writeln!(io::stderr(), "entrepot: {message}");
}

/// When memory runs out, parts of a program that were moved to the disk come back
/// too slowly to report it.
fn stay_in_memory() {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: no memory of ours is involved, it is only kept from moving.
        if unsafe { libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE) } != 0 {
            let error = io::Error::last_os_error();
            log(format_args!(
                "can't stay in memory, so reports may be late: {error}"
            ));
        }
    }
}
