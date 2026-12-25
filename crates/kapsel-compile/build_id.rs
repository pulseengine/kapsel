// The compiler's build identity, shared by build.rs and the tests
// (`include!`d by both).

/// Inputs, relative to the kapsel-compile crate's directory. A directory
/// counts every file below it. `Cargo.lock` pins every dependency the
/// emitted code depends on (wasm-encoder and the rest): upgrading one
/// changes the identity.
const BUILD_ID_INPUTS: &[&str] = &[
    "src",
    "Cargo.toml",
    "../kapsel-ast/src",
    "../kapsel-plan/src",
    "../../wit/kapsel-shell.wit",
    "../../Cargo.lock",
];

fn build_id_files(p: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let md = std::fs::metadata(p)
        .unwrap_or_else(|e| panic!("build identity input {}: {e}", p.display()));
    if md.is_dir() {
        let mut entries: Vec<std::path::PathBuf> = std::fs::read_dir(p)
            .unwrap_or_else(|e| panic!("build identity input {}: {e}", p.display()))
            .map(|e| e.expect("directory entry").path())
            .collect();
        entries.sort();
        for e in entries {
            build_id_files(&e, out);
        }
    } else {
        out.push(p.to_path_buf());
    }
}

/// The sha256 (hex) over every input file's name and contents, each
/// length-prefixed so no two different trees hash the same stream.
/// `read` reads a file's contents; `input` is told each input named.
fn build_id(
    dir: &std::path::Path,
    read: &mut dyn FnMut(&std::path::Path) -> Vec<u8>,
    input: &mut dyn FnMut(&str),
) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for i in BUILD_ID_INPUTS {
        input(i);
        let mut all = Vec::new();
        build_id_files(&dir.join(i), &mut all);
        for f in all {
            let rel = f
                .strip_prefix(dir)
                .unwrap_or(&f)
                .to_string_lossy()
                .into_owned();
            let bytes = read(&f);
            h.update((rel.len() as u64).to_le_bytes());
            h.update(rel.as_bytes());
            h.update((bytes.len() as u64).to_le_bytes());
            h.update(&bytes);
        }
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}
