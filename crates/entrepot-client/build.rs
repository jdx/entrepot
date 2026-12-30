//! Puts the program for macOS into the one for Linux, which copies it to Macs.

use std::path::PathBuf;
use std::{env, fs};

const VARIABLE: &str = "ENTREPOT_MACOS_PROGRAM";

fn main() {
    println!("cargo:rerun-if-env-changed={VARIABLE}");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("macos");
    let program = env::var_os(VARIABLE).filter(|path| !path.is_empty());
    let Some(path) = program.map(PathBuf::from) else {
        // Not there, which `ssh::program_for` reports when it is needed.
        fs::write(out, "").unwrap();
        return;
    };
    println!("cargo:rerun-if-changed={}", path.display());
    let program = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    // A 64-bit Mach-O file for ARM.
    assert!(
        program.starts_with(b"\xcf\xfa\xed\xfe\x0c\0\0\x01"),
        "{} is not a program for Macs with Apple silicon",
        path.display()
    );
    // Both ends rely on being the same build.
    let build = env::var("DEP_ENTREPOT_BUILD").unwrap();
    let mark = format!("entrepot build {build};");
    assert!(
        program
            .windows(mark.len())
            .any(|part| part == mark.as_bytes()),
        "{} was built from other sources than these",
        path.display()
    );
    fs::write(out, program).unwrap();
}
