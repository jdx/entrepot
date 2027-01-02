//! Read the dashboard through the same Access application as the web page.
use jdx_err::{Context as _, OptionExt as _, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::fmt::Write as _;
use std::io::{self, IsTerminal as _, Write as _};
use std::time::Duration;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    host: String,
}

const INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug)]
struct Temporary(String);

impl std::fmt::Display for Temporary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Temporary {}

fn refresh(
    watch: bool,
    mut read: impl FnMut() -> Result<Value>,
    mut pause: impl FnMut(Duration),
) -> Result<Value> {
    loop {
        match read() {
            Err(error) if watch && error.is::<Temporary>() => {
                eprintln!("entrepot: refresh failed ({error}), retrying in one minute");
                pause(INTERVAL);
            }
            result => return result,
        }
    }
}

// Never include the header value or the underlying request in diagnostics.
fn credential(name: &str, value: &str) -> Result<ureq::http::HeaderValue> {
    ensure!(
        value.bytes().all(|b| b.is_ascii_graphic()) && !value.is_empty(),
        "invalid credential in {name}"
    );
    let mut header = ureq::http::HeaderValue::from_str(value)
        .map_err(|_| jdx_err::err!("invalid credential in {name}"))?;
    header.set_sensitive(true);
    Ok(header)
}

fn retry_status(code: u16) -> bool {
    matches!(code, 408 | 429 | 500..=599)
}

// ureq 3.6 reports CONNECT statuses only in this string. Don't print proxy
// details or keep retrying unknown errors that may require configuration.
fn temporary_proxy(reason: &str) -> bool {
    reason == "proxy server did not respond"
        || reason
            .strip_prefix("proxy server responded ")
            .and_then(|s| s.split('/').next()?.parse::<u16>().ok())
            .is_some_and(retry_status)
}

fn request_error(error: ureq::Error) -> jdx_err::Report {
    use ureq::Error;
    match error {
        Error::Io(_)
        | Error::Timeout(_)
        | Error::Protocol(_)
        | Error::HostNotFound
        | Error::ConnectionFailed => {
            Temporary("could not complete the fleet request".into()).into()
        }
        Error::ConnectProxyFailed(reason) if temporary_proxy(&reason) => {
            Temporary("the fleet proxy is unavailable".into()).into()
        }
        Error::ConnectProxyFailed(_) | Error::InvalidProxyUrl => jdx_err::err!(
            "could not connect through the proxy. Check proxy configuration and credentials"
        ),
        Error::Http(_) | Error::BadUri(_) => {
            jdx_err::err!("invalid fleet request. Check the host and Access credentials")
        }
        Error::BodyExceedsLimit(_) => jdx_err::err!("fleet report exceeds 8 MiB"),
        _ => jdx_err::err!("fleet request failed. Check the hub and HTTPS configuration"),
    }
}

fn fetch() -> Result<Value> {
    let home = std::env::home_dir().context("no home directory")?;
    let path = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".config"))
        .join("entrepot/fleet.toml");
    let settings: Settings = toml::from_str(
        &std::fs::read_to_string(&path)
            .wrap_err_with(|| format!("set host in {}", path.display()))?,
    )?;
    let host = settings.host;
    ensure!(
        !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)),
        "use a hostname without a protocol or path"
    );
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .new_agent();
    let req = agent.get(format!("https://{host}/api/fleet"));
    let var = |name| std::env::var(name).ok().filter(|s| !s.is_empty());
    let req = if let Some(jwt) = var("ENTREPOT_FLEET_JWT") {
        req.header("cf-access-token", credential("ENTREPOT_FLEET_JWT", &jwt)?)
    } else if let (Some(id), Some(secret)) = (
        var("ENTREPOT_FLEET_CLIENT_ID"),
        var("ENTREPOT_FLEET_CLIENT_SECRET"),
    ) {
        req.header(
            "CF-Access-Client-Id",
            credential("ENTREPOT_FLEET_CLIENT_ID", &id)?,
        )
        .header(
            "CF-Access-Client-Secret",
            credential("ENTREPOT_FLEET_CLIENT_SECRET", &secret)?,
        )
    } else {
        bail!(
            "sign in with ENTREPOT_FLEET_JWT or set ENTREPOT_FLEET_CLIENT_ID and ENTREPOT_FLEET_CLIENT_SECRET"
        );
    };
    let mut reply = req.call().map_err(request_error)?;
    let status = reply.status();
    if retry_status(status.as_u16()) {
        return Err(Temporary(format!("fleet hub returned {status}")).into());
    }
    ensure!(
        status.is_success(),
        "fleet hub returned {status}. Check Cloudflare Access and the hub version"
    );
    let data: Value = serde_json::from_str(
        &reply
            .body_mut()
            .with_config()
            .limit(8 * 1024 * 1024)
            .read_to_string()
            .map_err(request_error)?,
    )
    .context("expected a fleet report. Check the Access login")?;
    ensure!(
        data["format"] == 1 && data["now"].is_u64() && data["machines"].is_array(),
        "unknown fleet format"
    );
    Ok(data)
}

fn clean(v: &Value) -> String {
    v.as_str()
        .unwrap_or("-")
        .chars()
        .filter(|c| !c.is_control())
        .take(160)
        .collect()
}
fn gib(v: &Value) -> String {
    v.as_f64()
        .map_or_else(|| "-".into(), |n| format!("{:.1}", n / 1073741824.0))
}
fn bars(values: &[Option<f64>]) -> String {
    let levels = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    values
        .iter()
        .map(|v| {
            v.map_or('·', |n| {
                levels[(n.clamp(0., 100.) * 0.07).round() as usize]
            })
        })
        .collect()
}
fn history(v: &Value) -> String {
    let values: Vec<_> = v["values"]
        .as_array()
        .into_iter()
        .flatten()
        .map(Value::as_f64)
        .collect();
    if values.iter().all(Option::is_none) {
        return "no samples".into();
    }
    let peak = values.iter().flatten().copied().fold(0.0, f64::max);
    format!("{}  max {peak:.0}%", bars(&values))
}

fn job_history(v: &Value, slots: Option<u64>) -> Option<String> {
    let values: Vec<_> = v["values"].as_array()?.iter().map(Value::as_f64).collect();
    if values.iter().all(Option::is_none) {
        return None;
    }
    let peak = v["max"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_f64)
        .chain(values.iter().flatten().copied())
        .fold(0.0, f64::max);
    let scale = slots.map_or(peak, |s| peak.max(s as f64)).max(1.0);
    let scaled: Vec<_> = values
        .iter()
        .map(|val| val.map(|n| (n / scale) * 100.0))
        .collect();
    Some(format!("{}  peak {peak:.0}", bars(&scaled)))
}

fn elapsed(seconds: u64) -> String {
    match seconds {
        0..=119 => format!("{seconds}s"),
        120..=3599 => format!("{}m", seconds / 60),
        3600..=86399 => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
        _ => format!("{}d {}h", seconds / 86400, seconds % 86400 / 3600),
    }
}

fn dashboard(data: &Value, only: Option<&str>) -> Result<String> {
    let now = data["now"].as_u64().context("missing hub time")?;
    let mut out = String::from(
        "FLEET    CPU and RAM used · last 24h, hourly means · oldest first (· = no samples)\n",
    );
    if data["looked"]
        .as_u64()
        .is_none_or(|t| now.saturating_sub(t) >= 300_000)
    {
        out.push_str("Warning: hub checks are overdue or have not started.\n");
    }
    if data["unsent"] == true {
        out.push_str("Warning: the last alert was not delivered.\n");
    }
    let mut found = false;
    for m in data["machines"].as_array().context("missing machines")? {
        if only.is_some_and(|name| m["name"].as_str() != Some(name)) {
            continue;
        }
        found = true;
        let age = m["seen"].as_u64().map_or_else(
            || "no report".to_owned(),
            |t| format!("last report {} ago", elapsed(now.saturating_sub(t) / 1000)),
        );
        let uptime = if m["state"].as_str() == Some("silent") {
            String::new()
        } else if let Some(restarted) = m["restarted"]
            .as_u64()
            .filter(|&at| now.saturating_sub(at) < 86_400_000)
        {
            format!(
                "   restarted {} ago",
                elapsed(now.saturating_sub(restarted) / 1000)
            )
        } else if let Some(up) = m["up"].as_u64() {
            format!("   up {}", elapsed(up))
        } else {
            String::new()
        };
        writeln!(
            out,
            "\n{}   {}   {}{}",
            clean(&m["name"]),
            clean(&m["state"]),
            age,
            uptime
        )?;
        if m["seen"].is_null() {
            continue;
        }
        if let Some(at) = m["rejected"]["at"].as_u64() {
            writeln!(
                out,
                "  Report rejected {} ago: {}",
                elapsed(now.saturating_sub(at) / 1000),
                clean(&m["rejected"]["why"])
            )?;
        }
        let f = &m["figures"];
        let cpu = f["cpu"]
            .as_f64()
            .map_or_else(|| "-".to_owned(), |n| format!("{n:.0}%"));
        let load = f["load"]
            .as_array()
            .and_then(|arr| Some((arr.first()?.as_f64()?, arr.get(1)?.as_f64()?)))
            .map_or_else(String::new, |(one, five)| {
                format!(" (load {one:.2}, {five:.2})")
            });
        let jobs = match (f["jobs"]["running"].as_u64(), f["jobs"]["queued"].as_u64()) {
            (Some(running), Some(queued)) => {
                let slots = f["jobs"]["slots"]
                    .as_u64()
                    .map_or_else(String::new, |s| format!("/{s}"));
                let queue = if queued > 0 {
                    let age = f["jobs"]["oldest_wait_s"]
                        .as_u64()
                        .map_or_else(String::new, |s| format!(", oldest {s}s"));
                    format!(" ({queued} queued{age})")
                } else {
                    String::new()
                };
                format!("   jobs {running}{slots}{queue}")
            }
            _ => String::new(),
        };
        writeln!(
            out,
            "  {}  {} threads   CPU {}{}   RAM {}/{} GiB available{}",
            clean(&f["system"]),
            f["threads"]
                .as_u64()
                .map_or_else(|| "-".into(), |n| n.to_string()),
            cpu,
            load,
            gib(&f["memory"]["available"]),
            gib(&f["memory"]["total"]),
            jobs
        )?;
        writeln!(
            out,
            "  CPU  {}\n  RAM  {}",
            history(&m["cpu"]),
            history(&m["memory"])
        )?;
        if let Some(line) = job_history(&m["jobs"], f["jobs"]["slots"].as_u64()) {
            writeln!(out, "  JOBS {line}")?;
        }
        for disk in f["disks"].as_array().into_iter().flatten() {
            writeln!(
                out,
                "  {}  {}/{} GiB free",
                clean(&disk["path"]),
                gib(&disk["free"]),
                gib(&disk["total"])
            )?;
        }
        for disk in m["disks"].as_array().into_iter().flatten() {
            let mut points = [None; 28];
            for point in disk["samples"].as_array().into_iter().flatten() {
                if let (Some(at), Some(used)) = (point["at"].as_u64(), point["used"].as_f64()) {
                    let back = now.saturating_sub(at) / 21_600_000;
                    if back < 28 {
                        points[27 - back as usize] = Some(used / 1073741824.0);
                    }
                }
            }
            if let (Some(first), Some(last)) = (
                points.iter().flatten().next(),
                points.iter().flatten().next_back(),
            ) {
                let peak = points.iter().flatten().copied().fold(0., f64::max);
                let scaled =
                    points.map(|x| x.map(|n| if peak > 0. { n / peak * 100. } else { 0. }));
                writeln!(
                    out,
                    "  {}  7d used {}  {first:.1} → {last:.1} GiB  peak {peak:.1}",
                    clean(&disk["path"]),
                    bars(&scaled)
                )?;
            }
        }
        for check in m["checks"].as_array().into_iter().flatten() {
            writeln!(
                out,
                "  {}  {}  {}",
                clean(&check["state"]),
                clean(&check["name"]),
                clean(&check["text"])
            )?;
        }
    }
    ensure!(
        found || only.is_none(),
        "machine is not configured on the hub"
    );
    if !found {
        out.push_str("No machines configured.\n");
    }
    Ok(out)
}

pub fn show(
    machine: Option<&str>,
    json: bool,
    watch: bool,
    file: Option<&std::path::Path>,
) -> Result<()> {
    loop {
        let mut data = if let Some(path) = file {
            let data: Value = serde_json::from_slice(&std::fs::read(path)?)?;
            ensure!(
                data["format"] == 1 && data["now"].is_u64() && data["machines"].is_array(),
                "unknown fleet format"
            );
            data
        } else {
            refresh(watch, fetch, std::thread::sleep)?
        };
        if let Some(name) = machine {
            let list = data["machines"]
                .as_array_mut()
                .context("missing machines")?;
            list.retain(|m| m["name"].as_str() == Some(name));
            ensure!(!list.is_empty(), "machine is not configured on the hub");
        }
        let mut screen = io::stdout().lock();
        if !json && file.is_some() {
            writeln!(screen, "Saved report (ages at capture)")?;
        }
        if json {
            writeln!(screen, "{data}")?;
        } else {
            if watch && io::stdout().is_terminal() {
                write!(screen, "\x1b[2J\x1b[H")?;
            }
            write!(screen, "{}", dashboard(&data, None)?)?;
        }
        screen.flush()?;
        drop(screen);
        if !watch {
            return Ok(());
        }
        std::thread::sleep(INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_credentials_stop_watch_without_printing_secrets() {
        for key in [
            "ENTREPOT_FLEET_JWT",
            "ENTREPOT_FLEET_CLIENT_ID",
            "ENTREPOT_FLEET_CLIENT_SECRET",
        ] {
            let error = refresh(
                true,
                || {
                    credential(key, "sensitive-value\n")?;
                    Ok(Value::Null)
                },
                |_| panic!("retried invalid credentials"),
            )
            .unwrap_err();
            assert!(error.to_string().contains(key));
            assert!(!format!("{error:?}").contains("sensitive-value"));
        }
        assert!(request_error(ureq::Error::ConnectionFailed).is::<Temporary>());
        assert!(!request_error(ureq::Error::BodyExceedsLimit(1)).is::<Temporary>());
        assert!(!request_error(ureq::Error::BadUri(String::new())).is::<Temporary>());
    }
    #[test]
    fn watch_retries_proxy_outages_but_not_denials() {
        let retry = |reason: &str| {
            request_error(ureq::Error::ConnectProxyFailed(reason.into())).is::<Temporary>()
        };
        assert!(retry("proxy server did not respond"));
        for code in [408, 429, 502, 503] {
            assert!(retry(&format!("proxy server responded {code}/{code}")));
        }
        for code in [400, 403, 407] {
            assert!(!retry(&format!("proxy server responded {code}/{code}")));
        }
        assert!(!retry("unknown"));
    }
    #[test]
    fn only_watch_retries_temporary_failures() {
        let mut replies = [
            Err(Temporary("503".into()).into()),
            Ok(serde_json::json!({"now": 2})),
        ]
        .into_iter();
        let mut delays = Vec::new();
        let report = refresh(true, || replies.next().unwrap(), |delay| delays.push(delay)).unwrap();
        assert_eq!(report["now"], 2);
        assert_eq!(delays, [INTERVAL]);
        assert!(
            refresh(
                false,
                || Err(Temporary("timeout".into()).into()),
                |_| panic!()
            )
            .is_err()
        );
        assert!(refresh(true, || bail!("missing credentials"), |_| panic!()).is_err());
    }
    #[test]
    fn gaps_are_not_idle() {
        assert_eq!(bars(&[None, Some(0.), Some(100.)]), "·▁█");
    }
    #[test]
    fn disk_bars_scale_to_positive_peaks_smaller_than_a_gib() {
        for (used, bar) in [(0, "▁"), (536870912, "█")] {
            let data = serde_json::json!({"now":100,"machines":[{"name":"oak","seen":99,
                "disks":[{"path":"/","samples":[{"at":99,"used":used}]}]}]});
            assert!(
                dashboard(&data, None)
                    .unwrap()
                    .contains(&format!("·{bar}  "))
            );
        }
    }
    #[test]
    fn late_and_missing_hosts_are_visible() {
        let data = serde_json::json!({"now":500000,"machines":[{"name":"oak","state":"silent","seen":100000,"rejected":{"at":470000,"why":"bad clock"},
            "checks":[{"name":"disk","state":"warn","text":"low\u{001b}[2J"}]},
            {"name":"elm","state":"never"}]});
        let view = dashboard(&data, None).unwrap();
        assert!(view.contains("Report rejected 30s ago: bad clock"));
        assert!(view.contains("6m ago") && view.contains("no report") && !view.contains('\x1b'));
        assert!(!dashboard(&data, Some("elm")).unwrap().contains("oak"));
        assert!(dashboard(&data, Some("absent")).is_err());
    }
    #[test]
    fn uptime_restarts_load_and_jobs_show_in_dashboard() {
        let now = 100_000_000u64;
        let data = serde_json::json!({
            "now": now,
            "machines": [
                {
                    "name": "oak",
                    "state": "ok",
                    "seen": now - 10_000,
                    "up": 172_800,
                    "figures": {
                        "system": "linux",
                        "threads": 32,
                        "cpu": 42,
                        "load": [3.5, 2.25],
                        "memory": { "available": 20_u64 << 30, "total": 64_u64 << 30 },
                        "jobs": { "running": 2, "queued": 1, "slots": 4 }
                    },
                    "jobs": {
                        "values": [null, 0.0, 2.5, 4.0],
                        "max": [null, 0, 4, 6]
                    }
                },
                {
                    "name": "elm",
                    "state": "ok",
                    "seen": now - 10_000,
                    "up": 300,
                    "restarted": now - 300_000,
                    "figures": { "system": "macos", "threads": 16, "cpu": 5 }
                }
            ]
        });
        let view = dashboard(&data, None).unwrap();
        assert!(view.contains("up 2d 0h"), "{view}");
        assert!(view.contains("CPU 42% (load 3.50, 2.25)"), "{view}");
        assert!(view.contains("jobs 2/4 (1 queued)"), "{view}");
        assert!(view.contains("JOBS ·▁▄▆  peak 6"), "{view}");
        assert!(view.contains("restarted 5m ago"), "{view}");
    }
}
