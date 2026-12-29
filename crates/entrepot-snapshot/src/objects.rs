//! The Git objects of a project on the worker, shared by its copies.

use crate::git::{self, plain};
use crate::tree::remove_all;
use entrepot_core::protocol::GitState;
use entrepot_core::{Hash, write_atomic};
use jdx_err::{Context as _, Result, ensure};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};

/// How many earlier commits to offer the other side to build a pack on.
const HAVE: usize = 32;

/// Several first runs may do this at once, and none may see a part of it. So
/// it appears complete, and the first one counts.
fn create(dir: &Path, object_format: &str) -> Result<()> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut name = dir.as_os_str().to_owned();
    name.push(format!(".{}-{n}.tmp", std::process::id()));
    let tmp = PathBuf::from(name);
    remove_all(&tmp)?;
    fs::create_dir_all(&tmp)?;
    git::stdout(
        plain(&tmp)
            .args(["init", "-q", "--bare", "--template="])
            .arg(format!("--object-format={object_format}")),
    )?;
    if let Err(e) = fs::rename(&tmp, dir) {
        remove_all(&tmp)?;
        if !dir.join("HEAD").exists() {
            return Err(e).wrap_err_with(|| format!("could not create {}", dir.display()));
        }
    }
    Ok(())
}

#[derive(Debug)]
pub struct Objects {
    dir: PathBuf,
    /// Lists objects that are here with everything they refer to. History that
    /// was cut off counts as complete only for the same cut, so each cut has
    /// its own list.
    complete: PathBuf,
}

impl Objects {
    pub fn open(dir: &Path, state: &GitState) -> Result<Self> {
        if !dir.join("HEAD").exists() {
            create(dir, &state.object_format)?;
        }
        let cut = if state.shallow.is_empty() {
            "full".to_owned()
        } else {
            Hash::of(&state.shallow).hex()
        };
        Ok(Self {
            dir: dir.to_owned(),
            complete: dir.join(format!("complete-{cut}")),
        })
    }

    fn complete(&self) -> Vec<String> {
        fs::read_to_string(&self.complete)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Which of `tips` have to be sent.
    pub fn missing(&self, tips: &[String]) -> Vec<String> {
        let complete: HashSet<_> = self.complete().into_iter().collect();
        tips.iter()
            .filter(|tip| !complete.contains(*tip))
            .cloned()
            .collect()
    }

    /// The most recent objects that are here with everything they refer to.
    pub fn have(&self) -> Vec<String> {
        let complete = self.complete();
        complete.iter().rev().take(HAVE).cloned().collect()
    }

    /// Store a pack that completes `tips`.
    pub fn receive(&self, pack: &mut dyn Read, tips: &[String]) -> Result<()> {
        let mut child = plain(&self.dir)
            .args(["index-pack", "--stdin", "--fix-thin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .wrap_err("could not run git on the worker")?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let copied = io::copy(pack, &mut stdin);
        drop(stdin);
        let out = child.wait_with_output()?;
        ensure!(
            out.status.success(),
            "could not store the Git objects: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        copied?;
        self.check(tips)?;

        // Newest last. HEAD is the first tip and the best base for a pack.
        let mut complete = self.complete();
        complete.retain(|object| !tips.contains(object));
        complete.extend(tips.iter().rev().cloned());
        write_atomic(&self.complete, (complete.join("\n") + "\n").as_bytes())?;
        Ok(())
    }

    fn check(&self, tips: &[String]) -> Result<()> {
        let found = git::feed(
            plain(&self.dir).args(["cat-file", "--batch-check"]),
            (tips.join("\n") + "\n").as_bytes(),
        )?;
        let found = String::from_utf8_lossy(&found);
        ensure!(
            !found.lines().any(|line| line.ends_with(" missing")),
            "the worker did not get all of the Git objects"
        );
        Ok(())
    }

    /// Join the packs once there are many, so that Git stays fast.
    pub fn tidy(dir: &Path) -> Result<()> {
        let packs = fs::read_dir(dir.join("objects/pack"))?
            .flatten()
            .filter(|f| f.path().extension().is_some_and(|e| e == "pack"))
            .count();
        if packs > 50 {
            // Nothing here has a ref, so all of it is "unreachable".
            git::stdout(plain(dir).args(["repack", "-a", "-d", "-q", "--keep-unreachable"]))?;
        }
        Ok(())
    }
}
