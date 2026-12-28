//! Names for a project and its worktrees that are the same on every run.

use entrepot_core::Hash;
use entrepot_core::protocol::Project;
use entrepot_snapshot::git::Repo;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

/// Two machines can have different projects at the same path.
fn machine() -> Vec<u8> {
    std::fs::read("/etc/machine-id")
        .ok()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| {
            let mut name = vec![0u8; 256];
            // SAFETY: the buffer is writable for its whole length.
            unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len() - 1) };
            name
        })
}

fn id(path: &Path) -> String {
    let mut bytes = machine();
    bytes.push(0);
    bytes.extend(path.as_os_str().as_bytes());
    Hash::of(&bytes).hex()[..8].to_owned()
}

pub fn project(repo: &Repo) -> Project {
    let dir = if repo.common_dir.file_name().is_some_and(|n| n == ".git") {
        repo.common_dir.parent().unwrap_or(&repo.common_dir)
    } else {
        &repo.common_dir
    };
    let name: String = dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .trim_start_matches('.')
        .trim_end_matches(".git")
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' => c,
            _ => '-',
        })
        .take(40)
        .collect();
    let name = if name.is_empty() {
        "project".into()
    } else {
        name
    };
    Project {
        id: format!("{name}-{}", id(&repo.common_dir)),
        name,
    }
}

pub fn worktree(git_dir: &Path) -> String {
    id(git_dir)
}
