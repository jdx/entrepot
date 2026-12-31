//! Types shared by the machine that asks for a run and the machine that does it.

#[cfg(unix)]
pub mod manifest;
#[cfg(unix)]
pub mod protocol;
pub mod size;

#[cfg(unix)]
pub use manifest::{Entry, Hash, Kind, Manifest, RelPath};

use std::fs::File;
use std::io::{self, Write as _};
use std::path::Path;

/// Write `data` to `path` so that a reader sees the old file or the new one,
/// never half of either.
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = Path::new(&tmp);
    let write = || {
        // Whatever is there isn't ours, and may be a link to something else.
        let _ = std::fs::remove_file(tmp);
        File::create_new(tmp)?.write_all(data)?;
        std::fs::rename(tmp, path)
    };
    let result = write();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

/// Quote a word for a POSIX shell.
pub fn sh_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// Tells which sources a program was built from. A program contains this text,
/// so that a build can check the one for another system that it takes in.
pub const BUILD: &str = concat!("entrepot build ", env!("ENTREPOT_BUILD"), ";");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sh_quote_keeps_quotes() {
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_does_not_follow_a_link_at_the_temporary_name() {
        let dir = tempfile::tempdir().unwrap();
        let theirs = dir.path().join("theirs");
        std::fs::write(&theirs, "theirs").unwrap();
        let tmp = format!("f.{}.tmp", std::process::id());
        std::os::unix::fs::symlink(&theirs, dir.path().join(tmp)).unwrap();
        write_atomic(&dir.path().join("f"), b"ours").unwrap();
        assert_eq!(std::fs::read(dir.path().join("f")).unwrap(), b"ours");
        assert_eq!(std::fs::read(&theirs).unwrap(), b"theirs");
    }

    #[test]
    fn write_atomic_replaces_and_leaves_no_temporary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
