//! macOS's services, as `launchctl print system` lists them. It is made for people
//! and could change, but nothing else tells an account without rights about them.

use crate::checks::State;
use jdx_err::{OptionExt as _, Result};

#[derive(Debug, PartialEq, Eq)]
pub struct Service<'a> {
    label: &'a str,
    runs: bool,
    /// How it ended the last time, if it did: an exit code, or a signal as a
    /// negative number.
    ended: Option<i32>,
}

/// Fails if the list isn't there or has a line of another form.
pub fn services(shown: &str) -> Result<Vec<Service<'_>>> {
    read(shown).context("launchctl lists the services in another way than expected")
}

fn read(shown: &str) -> Option<Vec<Service<'_>>> {
    let mut lines = shown.lines();
    lines.find(|line| line.trim() == "services = {")?;
    let mut services = Vec::new();
    for line in lines {
        if line.trim() == "}" {
            return (!services.is_empty()).then_some(services);
        }
        let mut fields = line.split_whitespace();
        let (pid, ended, label) = (fields.next()?, fields.next()?, fields.next()?);
        services.push(Service {
            label,
            runs: pid.parse::<u32>().ok()? != 0,
            // `-` or `(pe)` if it never ended.
            ended: ended.parse().ok(),
        });
    }
    None
}

pub fn judge(label: &str, services: &[Service]) -> (State, String) {
    match services.iter().find(|service| service.label == label) {
        None => (State::Fail, format!("{label} doesn't exist")),
        Some(service) if service.runs => (State::Ok, format!("{label} is running")),
        Some(service) => {
            let how = match service.ended {
                None => "it never did".to_owned(),
                Some(code) if code < 0 => format!("signal {}", -i64::from(code)),
                Some(code) => format!("exit code {code}"),
            };
            (State::Fail, format!("{label} isn't running ({how})"))
        }
    }
}

/// Those that don't run and ended with an error. Many of Apple's own do that all
/// the time, so they don't count.
pub fn failed<'a>(services: &[Service<'a>]) -> Vec<&'a str> {
    services
        .iter()
        .filter(|service| !service.runs && service.ended.is_some_and(|code| code != 0))
        .map(|service| service.label)
        .filter(|label| !label.starts_with("com.apple."))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHOWN: &str = "system = {
\ttype = system
\tservices = {
\t\t     869      - \tcom.example.runner
\t\t     870     78 \tcom.example.again
\t\t       0      0 \tcom.example.done
\t\t       0      1 \tcom.example.broken
\t\t       0     -9 \tcom.example.killed
\t\t       0   (pe) \tcom.example.waiting
\t\t       0      1 \tcom.apple.noise
\t}

\tendpoints = {
\t\t 0x2245f    M   D   com.example.other
\t}
}
";

    #[test]
    fn only_a_running_service_is_fine() {
        let services = services(SHOWN).unwrap();
        let judge = |name: &str| judge(&format!("com.example.{name}"), &services);
        assert_eq!(judge("runner").0, State::Ok);
        assert_eq!(judge("again").0, State::Ok);
        for (name, why) in [
            ("done", "(exit code 0)"),
            ("broken", "(exit code 1)"),
            ("killed", "(signal 9)"),
            ("waiting", "(it never did)"),
            ("other", "doesn't exist"),
        ] {
            let (state, text) = judge(name);
            assert_eq!(state, State::Fail);
            assert!(text.contains(why), "{text}");
        }
    }

    #[test]
    fn a_service_that_ended_with_an_error_failed() {
        let services = services(SHOWN).unwrap();
        assert_eq!(
            failed(&services),
            ["com.example.broken", "com.example.killed"]
        );
    }

    #[test]
    fn an_unknown_form_is_not_an_empty_list() {
        assert!(services("").is_err());
        assert!(services("services = {\n}\n").is_err());
        assert!(services("services = {\n\t\t1 -\tcom.example.a\n").is_err());
        assert!(services("services = {\n\t\tcom.example.a = 1\n}\n").is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_real_list_can_be_read() {
        let shown = std::process::Command::new("/bin/launchctl")
            .args(["print", "system"])
            .output()
            .unwrap();
        let shown = String::from_utf8(shown.stdout).unwrap();
        let services = services(&shown).unwrap();
        assert_eq!(judge("com.apple.logd", &services).0, State::Ok);
    }
}
