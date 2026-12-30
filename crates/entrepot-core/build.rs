//! Computes a number that is the same for two programs exactly when they come
//! from the same sources, whatever system they are for.

use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = vec![root.join("Cargo.toml"), root.join("Cargo.lock")];
    let packages = list(&root.join("crates"));
    // Finder leaves files such as `.DS_Store`.
    for package in packages.into_iter().filter(|path| path.is_dir()) {
        files.extend([package.join("Cargo.toml"), package.join("build.rs")]);
        add(&package.join("src"), &mut files);
    }
    let mut hasher = blake3::Hasher::new();
    for file in files {
        // Not all have a build script. Cargo would take a missing file for one that
        // always changes. One that is made later changes the directory.
        if file.exists() {
            println!("cargo:rerun-if-changed={}", file.display());
        }
        let content = fs::read(&file).unwrap_or_default();
        let name = file.strip_prefix(&root).expect("it is in there");
        for part in [name.as_os_str().as_encoded_bytes(), &content] {
            hasher.update(&(part.len() as u64).to_le_bytes());
            hasher.update(part);
        }
    }
    let build = &hasher.finalize().to_hex()[..32];
    println!("cargo:rustc-env=ENTREPOT_BUILD={build}");
    // For the build script of `entrepot-client`.
    println!("cargo:build={build}");
}

fn add(dir: &Path, files: &mut Vec<PathBuf>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    for path in list(dir) {
        if path.is_dir() {
            add(&path, files);
        } else {
            files.push(path);
        }
    }
}

fn list(dir: &Path) -> Vec<PathBuf> {
    println!("cargo:rerun-if-changed={}", dir.display());
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    let mut paths: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
    paths.sort();
    paths
}
