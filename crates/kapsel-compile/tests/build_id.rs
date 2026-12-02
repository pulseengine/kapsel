//! The build identity covers every input that decides the emitted code:
//! recomputed here with build.rs's own function, it equals the exported
//! `BUILD_ID`, and it changes when Cargo.lock does (a dependency upgrade
//! invalidates cached modules).

#![allow(dead_code)]

include!("../build_id.rs");

fn dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn id_with(change: &str) -> String {
    build_id(
        &dir(),
        &mut |f| {
            let mut v = std::fs::read(f).unwrap();
            if f.ends_with(change) {
                v.extend_from_slice(b"\n# changed\n");
            }
            v
        },
        &mut |_| {},
    )
}

#[test]
fn build_id_is_the_exported_one() {
    assert_eq!(id_with("\0none"), kapsel_compile::BUILD_ID);
}

#[test]
fn a_cargo_lock_change_changes_the_build_id() {
    assert!(BUILD_ID_INPUTS.contains(&"../../Cargo.lock"));
    assert_ne!(id_with("Cargo.lock"), kapsel_compile::BUILD_ID);
    assert_ne!(id_with("kapsel-shell.wit"), kapsel_compile::BUILD_ID);
}
