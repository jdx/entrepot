//! Running Git, which decides what belongs to a worktree.

use entrepot_core::protocol::GitState;
use eyre::{Context as _, Result, bail, ensure};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::io::Write as _;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

/// Git with nothing from the environment that could point it at another
/// repository, as happens inside a Git hook.
pub(crate) fn command(dir: &Path) -> Command {
    let mut git = Command::new("git");
    git.current_dir(dir).env("LC_ALL", "C");
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_PREFIX",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        "GIT_LITERAL_PATHSPECS",
        "GIT_GLOB_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
    ] {
        git.env_remove(name);
    }
    // Reading must not take the lock that the person's own Git needs.
    git.env("GIT_OPTIONAL_LOCKS", "0");
    git
}

/// Git on the worker, where the account's settings must not matter.
pub(crate) fn plain(dir: &Path) -> Command {
    let mut git = command(dir);
    git.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    git
}

pub(crate) fn output(git: &mut Command) -> Result<Output> {
    git.stdin(Stdio::null())
        .output()
        .wrap_err("could not run git")
}

pub(crate) fn stdout(git: &mut Command) -> Result<Vec<u8>> {
    let out = output(git)?;
    check(git, &out)?;
    Ok(out.stdout)
}

fn check(git: &Command, out: &Output) -> Result<()> {
    if !out.status.success() {
        let args: Vec<_> = git.get_args().map(OsStr::to_string_lossy).collect();
        bail!(
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

pub(crate) fn feed(git: &mut Command, input: &[u8]) -> Result<Vec<u8>> {
    let mut child = git
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .wrap_err("could not run git")?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let out = std::thread::scope(|scope| {
        // Git may stop reading early; its exit status says whether that is bad.
        scope.spawn(move || stdin.write_all(input));
        child.wait_with_output()
    })?;
    check(git, &out)?;
    Ok(out.stdout)
}

/// One line of output without its newline.
pub(crate) fn line(git: &mut Command) -> Result<Vec<u8>> {
    let mut out = stdout(git)?;
    if out.last() == Some(&b'\n') {
        out.pop();
    }
    Ok(out)
}

pub(crate) fn path(bytes: Vec<u8>) -> PathBuf {
    PathBuf::from(std::ffi::OsString::from_vec(bytes))
}

pub(crate) fn split_nul(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split(|b| *b == 0).filter(|s| !s.is_empty())
}

/// Where a repository keeps its things.
#[derive(Debug, Clone)]
pub struct Repo {
    pub root: PathBuf,
    /// This worktree's own Git directory.
    pub git_dir: PathBuf,
    /// The one all of the repository's worktrees share.
    pub common_dir: PathBuf,
    /// Set while Git runs a hook for a partial commit.
    pub(crate) index_file: Option<PathBuf>,
}

impl Repo {
    pub fn find(dir: &Path) -> Result<Self> {
        // Not `command`: in a hook, the environment names the right repository.
        let mut git = Command::new("git");
        git.current_dir(dir).env("LC_ALL", "C").args([
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--absolute-git-dir",
            "--git-common-dir",
        ]);
        let out = output(&mut git)?;
        if !out.status.success() {
            bail!(
                "{} is not in a Git worktree, which entrepot needs to know what to send ({})",
                dir.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let mut lines = out.stdout.split(|b| *b == b'\n');
        let mut next = || path(lines.next().unwrap_or_default().to_vec());
        let (root, git_dir, common_dir) = (next(), next(), next());
        ensure!(
            root.is_absolute() && common_dir.is_absolute(),
            "git did not say where the worktree is"
        );
        let index_file = std::env::var_os("GIT_INDEX_FILE")
            .filter(|f| !f.is_empty())
            .map(|f| root.join(f));
        Ok(Self {
            root,
            git_dir,
            common_dir,
            index_file,
        })
    }

    pub(crate) fn git(&self) -> Command {
        let mut git = command(&self.root);
        if let Some(index) = &self.index_file {
            git.env("GIT_INDEX_FILE", index);
        }
        git
    }

    /// The Git directories of this repository's worktrees that still exist.
    pub fn worktrees(&self) -> Vec<PathBuf> {
        let mut found = vec![self.common_dir.clone()];
        let Ok(dirs) = std::fs::read_dir(self.common_dir.join("worktrees")) else {
            return found;
        };
        for dir in dirs.flatten() {
            let gitdir = std::fs::read(dir.path().join("gitdir")).unwrap_or_default();
            let file = path(gitdir.trim_ascii_end().to_vec());
            // Relative when Git was told to write relative links.
            if dir.path().join(file).exists() {
                found.push(dir.path());
            }
        }
        found
    }

    pub(crate) fn state(&self, index: Vec<u8>) -> Result<GitState> {
        let verify = output(
            self.git()
                .args(["rev-parse", "-q", "--verify", "HEAD^{commit}"]),
        )?;
        let commit = verify
            .status
            .success()
            .then(|| String::from_utf8_lossy(&verify.stdout).trim().to_owned());
        let branch = output(self.git().args(["symbolic-ref", "-q", "HEAD"]))?;
        let branch = branch
            .status
            .success()
            .then(|| String::from_utf8_lossy(&branch.stdout).trim().to_owned());

        let mut tags = Vec::new();
        if commit.is_some() {
            let refs = stdout(self.git().args([
                "for-each-ref",
                "--merged=HEAD",
                "--format=%(objectname) %(refname)",
                "refs/tags",
            ]))?;
            for line in String::from_utf8_lossy(&refs).lines() {
                if let Some((object, name)) = line.split_once(' ') {
                    tags.push((object.to_owned(), name.to_owned()));
                }
            }
        }

        let mut tips: Vec<String> = commit.iter().cloned().collect();
        tips.extend(tags.iter().map(|(object, _)| object.clone()));
        tips.extend(self.staged_objects(&index, commit.is_some())?);
        let mut seen = HashSet::new();
        tips.retain(|tip| seen.insert(tip.clone()));

        Ok(GitState {
            branch,
            commit,
            tags,
            index,
            tips,
            shallow: std::fs::read(self.common_dir.join("shallow")).unwrap_or_default(),
            excludes: self.excludes()?,
            config: self.config()?,
            object_format: String::from_utf8_lossy(&line(
                self.git().args(["rev-parse", "--show-object-format"]),
            )?)
            .into_owned(),
        })
    }

    /// Staged file contents that HEAD doesn't have.
    fn staged_objects(&self, index: &[u8], has_head: bool) -> Result<Vec<String>> {
        let mut objects = Vec::new();
        for entry in IndexEntry::all(index) {
            if (!has_head || entry.stage != b"0") && !entry.is_submodule() {
                objects.push(String::from_utf8_lossy(entry.object).into_owned());
            }
        }
        if has_head {
            let raw = stdout(self.git().args([
                "diff-index",
                "--cached",
                "--raw",
                "-z",
                "--no-renames",
                "--no-abbrev",
                "--ignore-submodules=none",
                "HEAD",
            ]))?;
            for change in split_nul(&raw).filter(|c| c.starts_with(b":")) {
                let fields: Vec<_> = change.split(|b| *b == b' ').collect();
                if let [_, mode, _, object, ..] = fields[..]
                    && mode != b"160000"
                    && object.iter().any(|b| *b != b'0')
                {
                    objects.push(String::from_utf8_lossy(object).into_owned());
                }
            }
        }
        // `git add -N` stages the empty file without storing it. Git knows that
        // object without being told.
        let empty = [
            "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391",
            "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813",
        ];
        objects.retain(|o| !empty.contains(&o.as_str()));
        Ok(objects)
    }

    fn excludes(&self) -> Result<Vec<u8>> {
        let mut excludes = Vec::new();
        let configured =
            output(
                self.git()
                    .args(["config", "--type=path", "--get", "core.excludesFile"]),
            )?;
        let global = if configured.status.success() {
            Some(path(configured.stdout.trim_ascii_end().to_vec()))
        } else {
            std::env::var_os("XDG_CONFIG_HOME")
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from)
                .or_else(|| std::env::home_dir().map(|home| home.join(".config")))
                .map(|dir| dir.join("git/ignore"))
        };
        let files = global
            .into_iter()
            .chain([self.common_dir.join("info/exclude")]);
        for file in files {
            if let Ok(rules) = std::fs::read(self.root.join(file)) {
                excludes.extend(rules);
                excludes.push(b'\n');
            }
        }
        Ok(excludes)
    }

    fn config(&self) -> Result<Vec<(String, String)>> {
        let out = output(self.git().args([
            "config",
            "-z",
            "--get-regexp",
            r"^core\.(autocrlf|eol|filemode)$",
        ]))?;
        Ok(split_nul(&out.stdout)
            .filter_map(|entry| {
                let entry = String::from_utf8_lossy(entry);
                let (name, value) = entry.split_once('\n')?;
                Some((name.to_owned(), value.to_owned()))
            })
            .collect())
    }

    /// Start writing a pack with `tips` and all they refer to, without what
    /// `have` already covers.
    pub fn pack(&self, tips: &[String], have: &[String]) -> Result<Child> {
        // Commits this repository doesn't have can't be used to leave things out.
        let known = if have.is_empty() {
            Vec::new()
        } else {
            feed(
                self.git().args(["cat-file", "--batch-check"]),
                (have.join("\n") + "\n").as_bytes(),
            )?
        };
        let mut input = tips.join("\n") + "\n";
        for line in String::from_utf8_lossy(&known).lines() {
            if !line.ends_with(" missing")
                && let Some((object, _)) = line.split_once(' ')
            {
                input += &format!("^{object}\n");
            }
        }
        let mut child = self
            .git()
            .args([
                "pack-objects",
                "--stdout",
                "--revs",
                "--thin",
                "--delta-base-offset",
                "-q",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .wrap_err("could not run git")?;
        // Git reads all of this before it writes anything.
        child
            .stdin
            .take()
            .expect("stdin is piped")
            .write_all(input.as_bytes())?;
        Ok(child)
    }
}

/// A line of `git ls-files -t --stage -z`: `<tag> <mode> <object> <stage>\t<path>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IndexEntry<'a> {
    pub tag: u8,
    pub mode: &'a [u8],
    pub object: &'a [u8],
    pub stage: &'a [u8],
    pub path: &'a [u8],
}

impl<'a> IndexEntry<'a> {
    pub fn all(index: &'a [u8]) -> impl Iterator<Item = IndexEntry<'a>> {
        split_nul(index).filter_map(Self::parse)
    }

    fn parse(line: &'a [u8]) -> Option<Self> {
        let tab = line.iter().position(|b| *b == b'\t')?;
        let mut fields = line[..tab].split(|b| *b == b' ');
        Some(Self {
            tag: *fields.next()?.first()?,
            mode: fields.next()?,
            object: fields.next()?,
            stage: fields.next()?,
            path: &line[tab + 1..],
        })
    }

    pub fn is_submodule(&self) -> bool {
        self.mode == b"160000"
    }

    /// In a sparse checkout, a file that is left out of the worktree on purpose.
    pub fn is_sparse(&self) -> bool {
        self.tag == b'S'
    }

    pub fn as_path(&self) -> &'a Path {
        Path::new(OsStr::from_bytes(self.path))
    }
}

pub(crate) const LIST_INDEX: [&str; 4] = ["ls-files", "-t", "--stage", "-z"];
