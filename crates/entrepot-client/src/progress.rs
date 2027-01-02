//! Only public progress from the dedicated worker channel is relayed.
//! The local supervisor owns the tree, output and policy.
use clx_protocol::{Activity, Completion, MAX_RECORD};
use serde_json::{Value, json};
use std::{collections::BTreeMap, os::unix::net::UnixDatagram};

pub struct Run {
    job: Option<Activity>,
    relay: Relay,
    reporter: Option<UnixDatagram>,
    stage: Option<String>,
}

#[derive(Default)]
struct Relay {
    parent: String,
    ids: BTreeMap<String, String>,
    line: Vec<u8>,
}

impl Run {
    pub fn new(quiet: bool) -> Self {
        let job = (!quiet).then(|| Activity::start("Remote build")).flatten();
        let parent = job
            .as_ref()
            .and_then(Activity::child_env)
            .and_then(|env| env.into_iter().find(|(key, _)| *key == "CLX_PARENT_ID"))
            .map(|(_, v)| v)
            .unwrap_or_default();
        let reporter = std::env::var_os("ENTREPOT_PROGRESS_SOCKET").and_then(|path| {
            let sock = UnixDatagram::unbound().ok()?;
            sock.set_nonblocking(true).ok()?;
            sock.connect(path).ok()?;
            Some(sock)
        });
        let mut run = Self {
            job,
            reporter,
            stage: None,
            relay: Relay {
                parent,
                ..Relay::default()
            },
        };
        run.stage("snapshot", "Snapshot");
        run.phase("snapshotting", 0, 0);
        run
    }

    pub fn attached(&self) -> bool {
        !self.relay.parent.is_empty()
    }

    fn stage(&mut self, key: &str, label: &str) {
        if !self.attached() {
            return;
        }
        let id = format!("{}.{}", self.relay.parent, key);
        if clx_protocol::send(
            &json!({"event":"start","id":id,"parent":self.relay.parent,"label":label}),
        )
        .is_ok()
        {
            self.stage = Some(id);
        }
    }

    fn end_stage(&mut self, detail: &str, ok: bool) {
        if let Some(id) = self.stage.take() {
            let _ = clx_protocol::send(&json!({"event":"message","id":id,"message":detail}));
            let _ = clx_protocol::send(
                &json!({"event":"finish","id":id,"outcome":if ok {"success"} else {"failure"}}),
            );
        }
    }

    pub fn snapshot(&mut self, manifest: &entrepot_core::Manifest) {
        if !self.attached() {
            return;
        }
        let mut count = 0;
        let mut bytes = 0u64;
        for entry in manifest.entries() {
            if let entrepot_core::Kind::File { size, .. } = &entry.kind {
                count += 1;
                bytes = bytes.saturating_add(*size);
            }
        }
        self.end_stage(
            &format!("{count} files · {}", entrepot_core::size::Size(bytes)),
            true,
        );
        self.stage("prepare", "Queue and setup");
    }

    pub fn started(&mut self, how: &entrepot_core::protocol::Started) {
        self.end_stage(
            &format!(
                "waited {:.1}s · prepared in {:.1}s · {} written",
                how.waited.as_secs_f64(),
                how.prepared.as_secs_f64(),
                how.written
            ),
            true,
        );
        self.phase("running", 0, 0);
    }

    pub fn cancel(mut self) {
        if let Some(id) = self.stage.take() {
            let _ = clx_protocol::send(
                &json!({"event":"finish","id":id,"outcome":"failure","result":"cancelled"}),
            );
        }
        drop(self.job.take());
    }

    pub fn phase(&mut self, name: &str, running: u32, ahead: u32) {
        self.report_phase(name, name, running, ahead)
    }

    fn report_phase(&self, name: &str, detail: &str, running: u32, ahead: u32) {
        if let Some(job) = &self.job {
            let _ = if name == "queued" {
                job.report(
                    &format!("queued · {running} running · {ahead} ahead"),
                    [
                        ("capacity_wait".into(), 1),
                        ("running".into(), running.into()),
                        ("ahead".into(), ahead.into()),
                    ]
                    .into(),
                )
            } else {
                job.report(
                    detail,
                    [(
                        "capacity_wait".into(),
                        u64::from(matches!(name, "memory" | "disk" | "worktree")),
                    )]
                    .into(),
                )
            };
        }
        if let Some(sock) = &self.reporter {
            // Only the phase and counts leave this process. No output,
            // paths, task labels or hostnames go to the build reporter.
            let _ = sock.send(format!("{name} {running} {ahead} remote").as_bytes());
        }
    }

    pub fn status(&mut self, s: &str) {
        if let Some((_, counts)) = s.split_once(" (")
            && (s.starts_with("waiting for its turn") || s.starts_with("waiting for a free slot"))
        {
            let mut numbers = counts
                .split_whitespace()
                .filter_map(|n| n.parse::<u32>().ok());
            self.phase(
                "queued",
                numbers.next().unwrap_or(0),
                numbers.next().unwrap_or(0),
            );
        } else if s.starts_with("waiting for memory") {
            self.phase("memory", 0, 0)
        } else if s == "waiting while this project's files are tidied" {
            self.report_phase("worktree", "waiting for project cleanup", 0, 0)
        } else if s.starts_with("waiting for another run in this worktree") {
            self.phase("worktree", 0, 0)
        } else if s.starts_with("waiting for disk") {
            self.phase("disk", 0, 0)
        } else if s.starts_with("installing") || s == "waiting for another run to fetch mise" {
            self.phase("preparing", 0, 0)
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        if !self.attached() {
            return;
        }
        self.relay.feed(bytes, |row| {
            let _ = clx_protocol::send(&row);
        });
    }
    pub fn finish(mut self, code: i32) {
        self.phase("exited", 0, 0);
        if let Some(job) = self.job.take() {
            let _ = job.report(&format!("command exited {code}"), Default::default());
            job.finish(if code == 0 {
                Completion::Success
            } else {
                Completion::Failure
            });
        }
    }
}

// A transport error has no command status. In particular, never send
// "exited" on this path, even if the client itself returns 125.
impl Drop for Run {
    fn drop(&mut self) {
        self.end_stage("Interrupted during setup", false);
        if let Some(job) = self.job.take() {
            let _ = job.report(
                "Infrastructure failure · no command result",
                Default::default(),
            );
            job.finish(Completion::Failure);
        }
    }
}

impl Relay {
    fn feed(&mut self, bytes: &[u8], mut send: impl FnMut(Value)) {
        for &b in bytes {
            if b == b'\n' {
                if self.line.len() < MAX_RECORD
                    && let Ok(row) = serde_json::from_slice(&self.line)
                    && let Some(mapped) = self.map(row)
                {
                    send(mapped);
                }
                self.line.clear();
            } else if self.line.len() < MAX_RECORD {
                self.line.push(b);
            }
        }
    }
    fn map(&mut self, mut row: Value) -> Option<Value> {
        let key = row["id"].as_str()?.to_owned();
        if !clx_protocol::valid_id(&key) || key == "root" {
            return None;
        }
        let start = row["event"] == "start";
        let id = if start {
            if self.ids.len() >= 4096 || self.ids.contains_key(&key) {
                return None;
            }
            row["parent"] = match row["parent"].as_str() {
                None | Some("root") => json!(self.parent),
                Some(parent) => json!(self.ids.get(parent)?),
            };
            format!("{}.r{}", self.parent, self.ids.len())
        } else {
            self.ids.get(&key)?.clone()
        };
        if row["event"] == "waiting" {
            row["on"] = json!(self.ids.get(row["on"].as_str()?)?);
        }
        row["id"] = json!(id);
        if serde_json::to_vec(&row).ok()?.len() >= MAX_RECORD {
            return None;
        }
        if start {
            self.ids.insert(key, id);
        }
        Some(row)
    }
}

#[test]
fn remote_records_cannot_finish_or_wait_on_local_jobs() {
    let mut relay = Relay {
        parent: "outer".into(),
        ..Relay::default()
    };
    let mut rows = vec![];
    for b in br#"{"event":"start","id":"x","label":"test"}
{"event":"finish","id":"outer","outcome":"success"}
{"event":"waiting","id":"x","on":"outer"}
{"event":"start","id":"outer","parent":"x","label":"subtask"}
"# {
        relay.feed(&[*b], |r| rows.push(r));
    }
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["parent"], "outer");
    assert_eq!(rows[1]["parent"], rows[0]["id"]);
    assert_ne!(rows[1]["id"], "outer");
}

#[test]
fn mise_fetch_is_preparation_and_cancellation_is_not_an_exit() {
    let (send, recv) = UnixDatagram::pair().unwrap();
    recv.set_nonblocking(true).unwrap();
    let mut run = Run {
        job: None,
        relay: Relay::default(),
        reporter: Some(send.try_clone().unwrap()),
        stage: None,
    };
    run.status("waiting for another run to fetch mise");
    run.status("waiting for another run in this worktree to finish");
    run.phase("preparing", 0, 0);
    run.status("waiting while this project's files are tidied");
    run.phase("preparing", 0, 0);
    run.status("waiting for its turn (4 running, 2 ahead)");
    run.phase("preparing", 0, 0);
    run.cancel();
    let mut buf = [0; 128];
    for expected in [
        "preparing 0 0 remote",
        "worktree 0 0 remote",
        "preparing 0 0 remote",
        "worktree 0 0 remote",
        "preparing 0 0 remote",
        "queued 4 2 remote",
        "preparing 0 0 remote",
    ] {
        let n = recv.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], expected.as_bytes());
    }
    assert_eq!(
        recv.recv(&mut buf).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
