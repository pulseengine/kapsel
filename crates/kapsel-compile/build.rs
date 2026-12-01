//! The compiler's build identity (`kapsel_compile::BUILD_ID`): a sha256 over
//! every input that decides what the compiler emits for a plan, namely this
//! crate's sources and manifest, the plan crate's sources and the WIT. Two
//! builds share an identity only when all of them are byte-identical, so the
//! module cache never serves a module that another compiler build made.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Inputs, relative to this crate's directory. A directory counts every file
/// below it.
const INPUTS: &[&str] = &[
    "src",
    "Cargo.toml",
    "../kapsel-plan/src",
    "../../wit/kapsel-shell.wit",
];

fn files(p: &Path, out: &mut Vec<PathBuf>) {
    let md = std::fs::metadata(p)
        .unwrap_or_else(|e| panic!("build identity input {}: {e}", p.display()));
    if md.is_dir() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(p)
            .unwrap_or_else(|e| panic!("build identity input {}: {e}", p.display()))
            .map(|e| e.expect("directory entry").path())
            .collect();
        entries.sort();
        for e in entries {
            files(&e, out);
        }
    } else {
        out.push(p.to_path_buf());
    }
}

fn main() {
    let dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let mut h = Sha256::new();
    for input in INPUTS {
        println!("cargo:rerun-if-changed={input}");
        let mut all = Vec::new();
        files(&dir.join(input), &mut all);
        for f in all {
            // Name and contents, each length-prefixed, so no two different
            // trees hash the same stream.
            let rel = f
                .strip_prefix(&dir)
                .unwrap_or(&f)
                .to_string_lossy()
                .into_owned();
            let bytes = std::fs::read(&f)
                .unwrap_or_else(|e| panic!("build identity input {}: {e}", f.display()));
            h.update((rel.len() as u64).to_le_bytes());
            h.update(rel.as_bytes());
            h.update((bytes.len() as u64).to_le_bytes());
            h.update(&bytes);
        }
    }
    let id: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    println!("cargo:rustc-env=KAPSEL_COMPILE_BUILD_ID={id}");
}
