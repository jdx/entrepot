//! Ask what the system already knows, without refreshing its lists.
use super::{Check, State, attempt, capture, left};
use jdx_err::Result;
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Cache(Option<(Instant, Check)>);

impl Cache {
    pub(super) fn check(&mut self, end: Instant) -> Check {
        self.get(Instant::now(), || {
            probe(left(end, Duration::from_secs(15))?)
        })
    }

    fn get(&mut self, now: Instant, probe: impl FnOnce() -> Result<usize>) -> Check {
        if let Some((until, check)) = &self.0
            && now < *until
        {
            return check.clone();
        }
        let count = probe();
        let minutes = if count.is_ok() { 60 } else { 5 };
        let outcome = attempt(count.map(|n| match n {
            0 => (State::Ok, "no updates listed".into()),
            1 => (State::Warn, "1 update available".into()),
            _ => (State::Warn, format!("{n} updates available")),
        }));
        let check = Check::new("OS updates", outcome);
        self.0 = Some((now + Duration::from_secs(minutes * 60), check.clone()));
        check
    }
}

// Diagnostics can contain repository URLs. Keep them out of reports.
fn list(command: &mut Command, limit: Duration) -> Result<(String, String)> {
    let name = command.get_program().to_string_lossy().into_owned();
    capture(command, limit).map_err(|_| jdx_err::err!("{name} failed or timed out"))
}

#[cfg(target_os = "linux")]
fn probe(limit: Duration) -> Result<usize> {
    let mut command = Command::new("/usr/bin/apt-get");
    command
        .args(["--simulate", "--with-new-pkgs", "upgrade"])
        .env("LC_ALL", "C");
    apt(&list(&mut command, limit)?.0)
}

#[cfg(any(target_os = "linux", test))]
fn apt(text: &str) -> Result<usize> {
    let count = text.lines().find_map(|line| {
        let (n, _) = line.split_once(" upgraded, ")?;
        n.parse().ok()
    });
    count.ok_or_else(|| jdx_err::err!("can't read the apt-get upgrade count"))
}

#[cfg(target_os = "macos")]
fn probe(limit: Duration) -> Result<usize> {
    let mut command = Command::new("/usr/sbin/softwareupdate");
    command
        .args(["--list", "--no-scan", "--product-types", "macOS"])
        .env("LC_ALL", "C");
    let (text, errors) = list(&mut command, limit)?;
    mac(&text, &errors)
}

#[cfg(any(target_os = "macos", test))]
fn mac(text: &str, errors: &str) -> Result<usize> {
    let count = text
        .lines()
        .filter(|line| {
            let line = line.trim_start();
            line.starts_with("* Label: ") || line.starts_with("- Label: ")
        })
        .count();
    jdx_err::ensure!(
        count > 0
            || text
                .lines()
                .chain(errors.lines())
                .any(|line| line.trim() == "No new software available."),
        "can't read the softwareupdate list"
    );
    Ok(count)
}

#[cfg(windows)]
fn probe(limit: Duration) -> Result<usize> {
    let root = std::env::var_os("SystemRoot").ok_or_else(|| jdx_err::err!("missing SystemRoot"))?;
    let mut command = Command::new(
        std::path::PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
    );
    command.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        r"
        $ErrorActionPreference = 'Stop'
        $searcher = (New-Object -ComObject Microsoft.Update.Session).CreateUpdateSearcher()
        $searcher.Online = $false
        $result = $searcher.Search('IsInstalled=0 and IsHidden=0 and Type=''Software''')
        if ($result.ResultCode -ne 2) { exit 1 }
        $result.Updates.Count
    ",
    ]);
    Ok(list(&mut command, limit)?.0.trim().parse()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_answer_can_clear_a_warning() {
        assert_eq!(
            apt("Reading lists...\n3 upgraded, 0 newly installed, 0 to remove and 1 not upgraded.")
                .unwrap(),
            3
        );
        assert_eq!(
            apt("0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.").unwrap(),
            0
        );
        assert!(apt("Reading lists...").is_err());
        assert_eq!(
            mac("* Label: macOS Update\n  Title: macOS Update", "").unwrap(),
            1
        );
        assert_eq!(
            mac("Software Update Tool", "No new software available.\n").unwrap(),
            0
        );
        assert_eq!(mac("- Label: optional", "").unwrap(), 1);
        assert_eq!(
            mac("* Label: recommended\n  - Label: optional", "").unwrap(),
            2
        );
        assert!(mac("Software Update Tool", "scan failed").is_err());
    }

    #[test]
    fn reports_repeat_until_the_next_look() {
        let mut cache = Cache::default();
        let now = Instant::now();
        let check = cache.get(now, || Ok(2));
        assert_eq!(check.state, State::Warn);
        assert_eq!(check.text, "2 updates available");
        let later = |minutes: u64| now + Duration::from_secs(60 * minutes);
        assert_eq!(cache.get(later(59), || panic!()).text, check.text);
        let error = cache.get(later(60), || apt(""));
        assert_eq!(error.state, State::Warn);
        assert!(error.text.contains("can't be checked"));
        assert_eq!(cache.get(later(65), || Ok(0)).state, State::Ok);
    }
}
