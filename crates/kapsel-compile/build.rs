//! The compiler's build identity (`kapsel_compile::BUILD_ID`): a sha256 over
//! every input that decides what the compiler emits for a plan, namely this
//! crate's sources and manifest, the sources of the syntax-tree and plan
//! crates, the WIT and the
//! workspace's Cargo.lock (the versions of every dependency). Two builds
//! share an identity only when all of them are byte-identical, so the
//! module cache never serves a module that another compiler build made.

include!("build_id.rs");

fn main() {
    let dir = std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"),
    );
    println!("cargo:rerun-if-changed=build_id.rs");
    let id = build_id(
        &dir,
        &mut |f| {
            std::fs::read(f).unwrap_or_else(|e| panic!("build identity input {}: {e}", f.display()))
        },
        &mut |i| println!("cargo:rerun-if-changed={i}"),
    );
    println!("cargo:rustc-env=KAPSEL_COMPILE_BUILD_ID={id}");
}
