//! What a snapshot contains: every file in the worktree, by the hash of its bytes.

use jdx_err::{Result, bail};
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fmt;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

/// A BLAKE3 hash.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Hash(pub [u8; 32]);

impl Hash {
    pub fn of(data: &[u8]) -> Self {
        Self(*blake3::hash(data).as_bytes())
    }

    pub fn hex(&self) -> String {
        blake3::Hash::from_bytes(self.0).to_hex().to_string()
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.hex()[..12])
    }
}

/// A path below the worktree's root, as the bytes the filesystem uses.
///
/// Both ends write and delete files by these paths, so a value can only be made
/// from a path that stays inside the root and outside its `.git`.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "Vec<u8>", into = "Vec<u8>")]
pub struct RelPath(Vec<u8>);

impl RelPath {
    pub fn new(bytes: impl Into<Vec<u8>>) -> Result<Self> {
        let bytes = bytes.into();
        let mut parts = bytes.split(|b| *b == b'/').peekable();
        let git = parts
            .peek()
            .is_some_and(|first| first.eq_ignore_ascii_case(b".git"));
        if git
            || bytes.contains(&0)
            || parts.any(|part| part.is_empty() || part == b"." || part == b"..")
        {
            bail!(
                "`{}` is not a path inside the worktree",
                String::from_utf8_lossy(&bytes)
            );
        }
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn as_path(&self) -> &Path {
        Path::new(OsStr::from_bytes(&self.0))
    }

    /// The directories above this path, outermost first, without the root.
    pub fn parents(&self) -> impl Iterator<Item = &Path> {
        self.0
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == b'/')
            .map(|(i, _)| Path::new(OsStr::from_bytes(&self.0[..i])))
    }
}

impl TryFrom<Vec<u8>> for RelPath {
    type Error = jdx_err::Report;

    fn try_from(bytes: Vec<u8>) -> Result<Self> {
        Self::new(bytes)
    }
}

impl From<RelPath> for Vec<u8> {
    fn from(path: RelPath) -> Self {
        path.0
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", String::from_utf8_lossy(&self.0))
    }
}

impl fmt::Debug for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// `mode` is the permission bits only.
    File {
        hash: Hash,
        size: u64,
        mode: u32,
    },
    Symlink {
        target: Vec<u8>,
    },
    /// Only for directories that Git keeps without content, such as a
    /// submodule that isn't checked out.
    Dir,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: RelPath,
    pub kind: Kind,
}

/// The files of a snapshot, sorted by path.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Entry>", into = "Vec<Entry>")]
pub struct Manifest {
    entries: Vec<Entry>,
}

impl Manifest {
    /// Fails when two entries can't both exist: the same path twice, or a path
    /// below something that isn't a directory.
    pub fn new(mut entries: Vec<Entry>) -> Result<Self> {
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        for pair in entries.windows(2) {
            if pair[0].path == pair[1].path {
                bail!("`{}` is in the snapshot twice", pair[0].path);
            }
        }
        let manifest = Self { entries };
        for entry in &manifest.entries {
            for parent in entry.path.parents() {
                if let Some(above) = manifest.get(parent.as_os_str().as_bytes())
                    && above.kind != Kind::Dir
                {
                    bail!("`{}` is below `{}`, a file", entry.path, above.path);
                }
            }
        }
        Ok(manifest)
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn get(&self, path: &[u8]) -> Option<&Entry> {
        self.entries
            .binary_search_by(|e| e.path.as_bytes().cmp(path))
            .ok()
            .map(|i| &self.entries[i])
    }

    /// Whether the snapshot has anything below this directory.
    pub fn has_below(&self, dir: &[u8]) -> bool {
        let mut prefix = dir.to_vec();
        prefix.push(b'/');
        let i = self
            .entries
            .partition_point(|e| e.path.as_bytes() < prefix.as_slice());
        self.entries
            .get(i)
            .is_some_and(|e| e.path.as_bytes().starts_with(&prefix))
    }
}

impl TryFrom<Vec<Entry>> for Manifest {
    type Error = jdx_err::Report;

    fn try_from(entries: Vec<Entry>) -> Result<Self> {
        Self::new(entries)
    }
}

impl From<Manifest> for Vec<Entry> {
    fn from(manifest: Manifest) -> Self {
        manifest.entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> Entry {
        Entry {
            path: RelPath::new(path).unwrap(),
            kind: Kind::File {
                hash: Hash::of(b""),
                size: 0,
                mode: 0o644,
            },
        }
    }

    #[test]
    fn paths_stay_inside_the_worktree() {
        for bad in [
            "",
            "/etc",
            "../x",
            "a/../b",
            "a//b",
            "a/",
            "./a",
            ".git",
            ".git/config",
            ".GIT/x",
            "a\0b",
        ] {
            assert!(RelPath::new(bad).is_err(), "{bad:?}");
        }
        for good in ["a", "a/b", ".gitignore", "a/.git/x", "..a"] {
            assert!(RelPath::new(good).is_ok(), "{good:?}");
        }
    }

    #[test]
    fn a_manifest_from_the_network_is_checked_too() {
        let bytes = postcard::to_stdvec(&(b"../../etc/passwd".to_vec())).unwrap();
        assert!(postcard::from_bytes::<RelPath>(&bytes).is_err());
        let bytes = postcard::to_stdvec(&vec![file("a"), file("a")]).unwrap();
        assert!(postcard::from_bytes::<Manifest>(&bytes).is_err());
    }

    #[test]
    fn impossible_trees_are_refused() {
        assert!(Manifest::new(vec![file("a"), file("a/b")]).is_err());
        // `a.x` sorts between `a` and `a/b`.
        assert!(Manifest::new(vec![file("a"), file("a.x"), file("a/b")]).is_err());
        assert!(Manifest::new(vec![file("a.x"), file("a/b")]).is_ok());
    }

    #[test]
    fn has_below_is_not_fooled_by_similar_names() {
        let m = Manifest::new(vec![file("a.x"), file("ab/c")]).unwrap();
        assert!(!m.has_below(b"a"));
        assert!(m.has_below(b"ab"));
    }
}
