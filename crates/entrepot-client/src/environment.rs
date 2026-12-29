//! Which environment variables travel with a command.
//!
//! Sending all of them would send credentials and paths that mean nothing on
//! the other machine. Sending none would make `RUSTFLAGS="-D warnings"` pass
//! silently. So variables that tools are known to read as options are sent, and
//! others have to be named with `--env`.

use jdx_err::{Result, bail};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;

const NAMES: &[&str] = &[
    "CARGO_ENCODED_RUSTFLAGS",
    "CARGO_INCREMENTAL",
    "CI",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "COLORTERM",
    "FORCE_COLOR",
    "LANG",
    "LANGUAGE",
    "MIRIFLAGS",
    "NO_COLOR",
    "RUSTC_BOOTSTRAP",
    "RUSTDOCFLAGS",
    "RUSTFLAGS",
    "RUSTUP_TOOLCHAIN",
    "TERM",
    "TZ",
];

const PREFIXES: &[&str] = &[
    "CARGO_BUILD_",
    "CARGO_PROFILE_",
    "CARGO_TERM_",
    "INSTA_",
    "LC_",
    "NEXTEST_",
    "PROPTEST_",
    "QUICKCHECK_",
    "RUST_",
];

/// Within those prefixes: programs and places on this machine.
const LOCAL: &[&str] = &[
    "CARGO_BUILD_BUILD_DIR",
    "CARGO_BUILD_RUSTC",
    "CARGO_BUILD_RUSTC_WRAPPER",
    "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    "CARGO_BUILD_RUSTDOC",
    "CARGO_BUILD_TARGET_DIR",
    "NEXTEST_BIN_EXE",
];

const SECRET: &[&str] = &["TOKEN", "SECRET", "PASSWORD", "CREDENTIAL", "API_KEY"];

fn is_sent(name: &str) -> bool {
    // The same as `RUSTFLAGS`, for one target.
    let flags = name.starts_with("CARGO_TARGET_") && name.ends_with("FLAGS");
    (flags || NAMES.contains(&name) || PREFIXES.iter().any(|p| name.starts_with(p)))
        && !LOCAL.contains(&name)
        && !SECRET.iter().any(|s| name.contains(s))
}

type Variables = Vec<(Vec<u8>, Vec<u8>)>;

/// The variables to send. `asked` are the values of `--env`: `NAME` or
/// `NAME=VALUE`.
pub fn select(
    environment: impl Iterator<Item = (OsString, OsString)>,
    asked: &[String],
) -> Result<Variables> {
    let environment: Vec<_> = environment.collect();
    let mut sent: Variables = environment
        .iter()
        .filter(|(name, _)| name.to_str().is_some_and(is_sent))
        .map(|(name, value)| (name.clone().into_vec(), value.clone().into_vec()))
        .collect();
    for variable in asked {
        let (name, value) = match variable.split_once('=') {
            Some((name, value)) => (name, value.as_bytes().to_vec()),
            None => match environment.iter().find(|(name, _)| name == &**variable) {
                Some((_, value)) => (&**variable, value.clone().into_vec()),
                None => bail!("--env {variable}: it isn't set here"),
            },
        };
        if name.is_empty() {
            bail!("--env {variable}: a name is missing");
        }
        sent.retain(|(known, _)| known != name.as_bytes());
        sent.push((name.into(), value));
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(asked: &[&str]) -> Vec<String> {
        let environment = [
            ("RUSTFLAGS", "-D warnings"),
            ("RUST_LOG", "debug"),
            ("CARGO_REGISTRY_TOKEN", "x"),
            ("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS", "-C a"),
            ("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER", "/x"),
            ("RUST_SECRET", "x"),
            ("CARGO_BUILD_TARGET_DIR", "/x"),
            ("GITHUB_TOKEN", "x"),
            ("PATH", "/bin"),
            ("DATABASE_URL", "x"),
        ];
        let asked: Vec<_> = asked.iter().map(|s| (*s).to_owned()).collect();
        let environment = environment.map(|(k, v)| (k.into(), v.into()));
        select(environment.into_iter(), &asked)
            .unwrap()
            .into_iter()
            .map(|(k, v)| {
                format!(
                    "{}={}",
                    String::from_utf8(k).unwrap(),
                    String::from_utf8(v).unwrap()
                )
            })
            .collect()
    }

    #[test]
    fn options_are_sent_and_secrets_are_not() {
        assert_eq!(
            names(&[]),
            [
                "RUSTFLAGS=-D warnings",
                "RUST_LOG=debug",
                "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS=-C a"
            ]
        );
    }

    #[test]
    fn others_are_sent_when_named() {
        assert_eq!(
            names(&["DATABASE_URL", "RUST_LOG=info", "NEW=a=b"]),
            [
                "RUSTFLAGS=-D warnings",
                "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS=-C a",
                "DATABASE_URL=x",
                "RUST_LOG=info",
                "NEW=a=b"
            ]
        );
        assert!(select([].into_iter(), &["MISSING".into()]).is_err());
        assert!(select([].into_iter(), &["=x".into()]).is_err());
    }
}
