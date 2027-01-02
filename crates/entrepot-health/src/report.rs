//! Sending what the checks found.

use crate::checks::{Check, Figures, Outcome};
use crate::config::Config;
#[cfg(unix)]
use crate::kernel::uptime;
use crate::key::Key;
#[cfg(windows)]
use entrepot_worker::machine::uptime;
use jdx_err::{Context as _, Result, bail};
use serde::Serialize;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use ureq::Agent;

/// Change it when a receiver of the old one couldn't understand the new one.
const FORMAT: u32 = 1;

/// Comes before the report in what is signed, so that the signature is good for
/// nothing else.
const PURPOSE: &str = "entrepot health report\n";

/// The hub refuses a longer report. `report.ts` has the same.
const LONGEST: usize = 64 << 10;

/// The hub cuts longer texts.
const LONGEST_TEXT: usize = 400;

#[derive(Serialize)]
struct Report<'a> {
    format: u32,
    machine: &'a str,
    version: &'a str,
    /// Milliseconds since 1970. Each report has to be newer than the one before.
    at: u64,
    /// Seconds since the machine started.
    up: u64,
    checks: &'a [Check],
    /// Only to be shown. The checks say what is wrong.
    figures: &'a Figures,
}

pub struct Sender {
    agent: Agent,
    url: String,
    machine: String,
    key: Key,
}

impl Sender {
    pub fn new(config: &Config, key: Key) -> Self {
        // The one that rustls recommends can't be linked for macOS on Linux: zig
        // crashes. This one lacks only protection from future quantum computers,
        // and reports hold no secrets. It fails if one is set already, which is as
        // good.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let agent = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .max_redirects(0)
            // To read the reason.
            .http_status_as_error(false)
            // The next report is a minute away.
            .max_idle_connections(0)
            .user_agent("entrepot")
            .build()
            .new_agent();
        Self {
            agent,
            url: format!("{}/report", config.send_to.trim_end_matches('/')),
            machine: config.machine.clone(),
            key,
        }
    }

    /// The report and its signature.
    fn write(&self, outcome: &Outcome, now: Duration, up: Duration) -> Result<(String, String)> {
        let mut checks = outcome.checks.clone();
        let mut longest = LONGEST_TEXT;
        // The names alone always fit, because the configuration limits them.
        let report = loop {
            for check in &mut checks {
                shorten(&mut check.text, longest);
            }
            let report = serde_json::to_string(&Report {
                format: FORMAT,
                machine: &self.machine,
                version: env!("CARGO_PKG_VERSION"),
                at: now.as_millis() as u64,
                up: up.as_secs(),
                checks: &checks,
                figures: &outcome.figures,
            })?;
            if report.len() <= LONGEST || longest == 0 {
                break report;
            }
            longest /= 2;
        };
        let signature = self.key.sign(format!("{PURPOSE}{report}").as_bytes())?;
        Ok((report, signature))
    }

    pub fn send(&self, outcome: &Outcome) -> Result<()> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .context("this machine's clock is wrong")?;
        let (report, signature) = self.write(outcome, now, uptime())?;
        let mut answer = self
            .agent
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Entrepot-Machine", &self.machine)
            .header("Entrepot-Signature", &signature)
            .send(&report)?;
        let status = answer.status();
        if status.is_success() {
            return Ok(());
        }
        let reason = answer
            .body_mut()
            .with_config()
            .limit(1000)
            .read_to_string()
            .unwrap_or_default();
        // It goes to a log that someone reads in a terminal.
        let reason: String = reason
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect();
        bail!("{status} {reason}");
    }
}

fn shorten(text: &mut String, longest: usize) {
    if text.chars().count() > longest {
        *text = text.chars().take(longest.saturating_sub(1)).collect();
        if longest > 0 {
            text.push('…');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checks::{DiskFigures, MOST_DISKS, MemoryFigures, State};
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
    use std::path::Path;

    #[test]
    fn the_largest_report_fits() {
        let config = "send_to = \"https://report.example.com\"\nmachine = \"oak\"\n[memory]";
        let (_, key) = Key::generate().unwrap();
        let sender = Sender::new(&Config::parse(config).unwrap(), key);
        let write = |text: &str| {
            let check = |n: usize| Check {
                // Quotes take twice the space.
                name: format!("{n:03}{}", "\"".repeat(197)),
                state: State::Fail,
                text: text.to_owned(),
                certain: false,
                wait: Some(u32::MAX),
            };
            let checks: Vec<_> = (0..100).map(check).collect();
            let disk = |n: usize| DiskFigures {
                path: format!("{n:03}{}", "\"".repeat(192)),
                free: u64::MAX,
                total: u64::MAX,
                percent: 100,
            };
            let outcome = Outcome {
                checks: checks.clone(),
                figures: Figures {
                    disks: (0..MOST_DISKS).map(disk).collect(),
                    ..Figures::default()
                },
            };
            let time = Duration::from_secs(1);
            let (body, _) = sender.write(&outcome, time, time).unwrap();
            assert!(body.len() <= LONGEST, "{}", body.len());
            let body: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(body["checks"].as_array().unwrap().len(), 100);
            assert_eq!(body["checks"][99]["name"], checks[99].name);
            body["checks"][99]["text"].as_str().unwrap().to_owned()
        };
        assert_eq!(write("short"), "short");
        assert!(write(&"🌳".repeat(1000)).ends_with('…'));
    }

    /// The hub's tests check the same file. To make it again, delete it, and run
    /// the tests here before those.
    #[test]
    fn the_hub_gets_what_its_tests_expect() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../hub/test/example.json");
        let check = |name: &str, state, text: &str| Check {
            name: name.to_owned(),
            state,
            text: text.to_owned(),
            certain: false,
            wait: (name == "memory").then_some(5),
        };
        let checks = [
            check("memory", State::Ok, "50.0 GiB of 64.0 GiB are available"),
            check(
                "disk /",
                State::Warn,
                "88% full, 60.0 GiB free. Look at “it”",
            ),
        ];
        let figures = Figures {
            system: "linux",
            threads: 32,
            cpu: Some(41),
            load: None,
            memory: Some(MemoryFigures {
                available: 50 << 30,
                total: 64 << 30,
            }),
            disks: vec![DiskFigures {
                path: "/".to_owned(),
                free: 60 << 30,
                total: 500 << 30,
                percent: 88,
            }],
            jobs: None,
        };
        let outcome = Outcome {
            checks: checks.to_vec(),
            figures,
        };
        let config = "send_to = \"https://report.example.com\"\nmachine = \"oak\"\n[memory]";
        let time = Duration::from_secs(1_767_787_200);
        let (_, key) = Key::generate().unwrap();
        let public = key.public();
        let sender = Sender::new(&Config::parse(config).unwrap(), key);
        let (body, signature) = sender.write(&outcome, time, time / 1000).unwrap();
        let new = serde_json::json!({ "key": public, "signature": signature, "body": body });
        if !path.exists() {
            std::fs::write(&path, format!("{new:#}\n")).unwrap();
        }
        let old: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for example in [&new, &old] {
            let part = |name: &str| example[name].as_str().unwrap();
            let decode = |name| STANDARD.decode(part(name)).unwrap();
            let signed = format!("{PURPOSE}{}", part("body"));
            UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, decode("key"))
                .verify(signed.as_bytes(), &decode("signature"))
                .unwrap();
        }
        // Apart from the version that made it, both are the same.
        let content = |example: &serde_json::Value| {
            let body = example["body"].as_str().unwrap();
            let mut body: serde_json::Value = serde_json::from_str(body).unwrap();
            assert!(body["version"].take().is_string());
            body
        };
        assert_eq!(content(&new), content(&old));
    }
}
