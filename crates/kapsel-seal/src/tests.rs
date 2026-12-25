use super::*;
use kapsel_plan::{Call, Grants, PAndOr, PLAN_SCHEMA, PPipeline, PStage, PWord, Span};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

fn plan(source: &str, argv: &[&str], grants: Grants, span_shift: u32) -> Plan {
    let call = Call {
        tool: None,
        argv: argv.iter().map(|a| PWord::literal(*a)).collect(),
        assignments: vec![],
        redirects: vec![],
        span: Span::new(span_shift, span_shift + 7),
    };
    Plan {
        schema: PLAN_SCHEMA.into(),
        source_sha256: hex_sha256(source.as_bytes()),
        body: vec![PAndOr {
            first: PPipeline {
                negated: false,
                stages: vec![PStage::Call(call)],
            },
            rest: vec![],
        }],
        grants,
        warnings: vec![],
    }
}

fn tmp(name: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let d = std::env::temp_dir().join(format!(
        "kapsel-seal-{}-{}-{name}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A valid empty component, the stand-in for the compiler's output.
fn stand_in(_: &Plan) -> Result<Vec<u8>, SealError> {
    Ok(wat::parse_str("(component)").unwrap())
}

const SRC: &str = "echo hi";

fn sealed(key: &SigningKey) -> (Plan, Vec<u8>) {
    let p = plan(SRC, &["echo", "hi"], Grants::default(), 0);
    let m = seal(&p, SRC, stand_in(&p).unwrap(), key).unwrap();
    (p, m)
}

#[test]
fn round_trip_returns_both_input_hashes() {
    let key = SigningKey::generate();
    let (p, m) = sealed(&key);
    let att = verify(&m, &p.normalized_sha256(), &key.trusted()).unwrap();
    let by = |n: &str| {
        att.inputs
            .iter()
            .find(|i| i.artifact.name == n)
            .unwrap()
            .artifact
            .clone()
    };
    assert_eq!(by(INPUT_SOURCE).hash, p.source_sha256);
    assert_eq!(by(INPUT_SOURCE).size, SRC.len() as u64);
    assert_eq!(by(INPUT_NORMALIZED_PLAN).hash, p.normalized_sha256());
    assert_eq!(
        by(INPUT_NORMALIZED_PLAN).size,
        serde_json::to_vec(&p.normalized()).unwrap().len() as u64
    );
    assert_eq!(att.tool.name, "kapsel-compile");
    assert_eq!(att.tool.version, COMPILER_VERSION);
    assert_eq!(att.tool.parameters["wit"], "kapsel:shell@0.1.0");
    assert_eq!(att.transformation_type.to_string(), "custom");
}

#[test]
fn source_must_match_the_plan() {
    let key = SigningKey::generate();
    let p = plan(SRC, &["echo", "hi"], Grants::default(), 0);
    let r = seal(&p, "something else", stand_in(&p).unwrap(), &key);
    assert!(matches!(r, Err(SealError::SourceMismatch)));
}

#[test]
fn flipped_byte_fails() {
    let key = SigningKey::generate();
    let (p, m) = sealed(&key);
    let trust = key.trusted();
    // Flip every byte in turn: no single-byte change may verify.
    for i in 0..m.len() {
        let mut bad = m.clone();
        bad[i] ^= 0x01;
        assert!(
            verify(&bad, &p.normalized_sha256(), &trust).is_err(),
            "flip at {i} verified"
        );
    }
}

#[test]
fn different_key_fails() {
    let key = SigningKey::generate();
    let (p, m) = sealed(&key);
    let other = SigningKey::generate();
    assert!(matches!(
        verify(&m, &p.normalized_sha256(), &other.trusted()),
        Err(SealError::BadSignature)
    ));
    assert!(verify(&m, &p.normalized_sha256(), &TrustedKeys::empty()).is_err());
}

#[test]
fn different_expected_hash_fails() {
    let key = SigningKey::generate();
    let (_, m) = sealed(&key);
    let other = plan(SRC, &["echo", "bye"], Grants::default(), 0);
    assert!(matches!(
        verify(&m, &other.normalized_sha256(), &key.trusted()),
        Err(SealError::Attestation(_))
    ));
}

#[test]
fn stripped_signature_fails() {
    let key = SigningKey::generate();
    let (p, m) = sealed(&key);
    let mut module = parse(&m).unwrap();
    module.sections.retain(|s| !matches!(s, Section::Custom(c) if c.is_signature_header() || c.is_signature_delimiter()));
    let mut stripped = Vec::new();
    module.serialize(&mut stripped).unwrap();
    assert!(matches!(
        verify(&stripped, &p.normalized_sha256(), &key.trusted()),
        Err(SealError::NotSigned)
    ));
}

#[test]
fn signed_without_attestation_fails() {
    let key = SigningKey::generate();
    let p = plan(SRC, &["echo", "hi"], Grants::default(), 0);
    let bare = parse(&stand_in(&p).unwrap()).unwrap();
    let signed = key.pair.sk.sign(bare, None).unwrap();
    let mut bytes = Vec::new();
    signed.serialize(&mut bytes).unwrap();
    assert!(matches!(
        verify(&bytes, &p.normalized_sha256(), &key.trusted()),
        Err(SealError::MissingAttestation)
    ));
}

#[test]
fn wsc_cli_accepts_a_library_sealed_module() {
    let dir = tmp("cli");
    let key = SigningKey::generate();
    let (_, m) = sealed(&key);
    let (module, pubkey) = (dir.join("m.wasm"), dir.join("k.pub"));
    std::fs::write(&module, &m).unwrap();
    key.pair.pk.to_file(&pubkey).unwrap();
    let run = |pk: &PathBuf| {
        std::process::Command::new("wsc")
            .args(["verify", "-K"])
            .arg(pk)
            .arg("-i")
            .arg(&module)
            .output()
            .ok()
    };
    let Some(ok) = run(&pubkey) else {
        eprintln!("wsc not on PATH: cross-check skipped");
        return;
    };
    assert!(
        ok.status.success(),
        "wsc verify failed: {}{}",
        String::from_utf8_lossy(&ok.stdout),
        String::from_utf8_lossy(&ok.stderr)
    );
    // Negative control: another key must be refused by the CLI too.
    let other = dir.join("other.pub");
    SigningKey::generate().pair.pk.to_file(&other).unwrap();
    assert!(!run(&other).unwrap().status.success());
}

#[test]
fn key_is_created_once_with_mode_0600_and_reloads() {
    let dir = tmp("keys");
    let a = SigningKey::load_or_create(&dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("kapsel.key"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    let b = SigningKey::load_or_create(&dir).unwrap();
    assert_eq!(a.public_pem(), b.public_pem());
    // The explicit-key path (`--key FILE`) reads the same file.
    let c = SigningKey::from_file(&dir.join("kapsel.key")).unwrap();
    assert_eq!(a.public_pem(), c.public_pem());
    let mut t = TrustedKeys::empty();
    t.add_file(&dir.join("kapsel.pub")).unwrap();
    let (p, m) = sealed(&a);
    verify(&m, &p.normalized_sha256(), &t).unwrap();
}

/// A key file or key directory owned by another user is not used. Files
/// owned by root stand in for them (skipped when the tests run as root).
#[test]
fn keys_owned_by_another_user_are_refused() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let owned = |r: Result<SigningKey, SealError>| match r {
        Err(SealError::InsecureKey(m)) => assert!(m.contains("owned by uid 0"), "{m}"),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("a root-owned key was used"),
    };
    owned(SigningKey::from_file(std::path::Path::new("/etc/hosts")));
    owned(SigningKey::load_or_create(std::path::Path::new("/usr/bin")));
}

/// `create_dirs` makes a missing key directory with mode 0700 and the
/// cache directory, and leaves existing ones as they are.
#[test]
fn create_dirs_makes_the_key_and_cache_directories() {
    use std::os::unix::fs::PermissionsExt;
    let d = tmp("dirs");
    let (keys, cache) = (d.join("h/keys"), d.join("h/cache"));
    let own = [(keys.clone(), "HOME"), (cache.clone(), "HOME")];
    create_dirs(&own, &[]).unwrap();
    let mode = std::fs::metadata(&keys).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    assert!(cache.is_dir());
    std::fs::write(keys.join("x"), "x").unwrap();
    create_dirs(&own, &[]).unwrap();
    assert!(keys.join("x").exists());
}

/// A default folder may stay missing only for lack of write permission, and
/// only below a real folder.
#[test]
fn only_a_real_folder_counts_as_not_writable() {
    use crate::keys::not_writable;
    use std::io::ErrorKind as K;
    let d = tmp("not-writable");
    std::fs::create_dir(d.join("real")).unwrap();
    std::fs::write(d.join("file"), "").unwrap();
    std::os::unix::fs::symlink("nowhere", d.join("link")).unwrap();
    std::os::unix::fs::symlink("real", d.join("good")).unwrap();
    let ok = |p: &str, k: K| not_writable(&d.join(p), &k.into());
    for (p, want) in [
        ("real/a/keys", true),
        ("good/a/keys", true),
        ("link/a/keys", false),
        ("file/a/keys", false),
        ("real", false),
        ("link", false),
    ] {
        assert_eq!(ok(p, K::PermissionDenied), want, "{p}");
        assert_eq!(ok(p, K::ReadOnlyFilesystem), want, "{p}");
        assert!(!ok(p, K::NotFound) && !ok(p, K::StorageFull), "{p}");
    }
}

// ---- cache ----

fn run(plan: &Plan, source: &str, cache: &Cache, key: &SigningKey) -> (Vec<u8>, CacheOutcome) {
    compile_sealed_with(plan, source, cache, key, stand_in).unwrap()
}

#[test]
fn whitespace_only_change_hits_and_argv_change_misses() {
    let key = SigningKey::generate();
    let cache = Cache::new(tmp("cache"));
    let a = plan("echo hi", &["echo", "hi"], Grants::default(), 0);
    let (m1, o1) = run(&a, "echo hi", &cache, &key);
    assert_eq!(o1, CacheOutcome::Miss(MissReason::Absent));

    let b = plan("echo    hi # note", &["echo", "hi"], Grants::default(), 4);
    assert_ne!(a.source_sha256, b.source_sha256);
    let (m2, o2) = run(&b, "echo    hi # note", &cache, &key);
    assert_eq!(o2, CacheOutcome::Hit);
    assert_eq!(m1, m2);

    let c = plan("echo bye", &["echo", "bye"], Grants::default(), 0);
    let (_, o3) = run(&c, "echo bye", &cache, &key);
    assert_eq!(o3, CacheOutcome::Miss(MissReason::Absent));
}

#[test]
fn a_fresh_module_returned_on_a_miss_verifies() {
    // The miss path verifies before returning; this pins the contract that
    // whatever reaches the host on a miss passes the same check a cache hit does.
    let key = SigningKey::generate();
    let cache = Cache::new(tmp("cache-miss-verify"));
    let p = plan("echo hi", &["echo", "hi"], Grants::default(), 0);
    let (m, o) = run(&p, "echo hi", &cache, &key);
    assert_eq!(o, CacheOutcome::Miss(MissReason::Absent));
    let att = verify(&m, &p.normalized_sha256(), &key.trusted()).unwrap();
    assert!(
        att.inputs
            .iter()
            .any(|i| i.artifact.hash == p.normalized_sha256())
    );
}

#[test]
fn a_miss_whose_fresh_module_does_not_verify_is_refused_and_not_cached() {
    // REQ-KS-021: the miss path calls `verify`. The module is signed by a key
    // the trust set lacks, so only that call can stop it.
    let key = SigningKey::generate();
    let other = SigningKey::generate();
    let cache = Cache::new(tmp("miss-untrusted"));
    let p = plan(SRC, &["echo", "hi"], Grants::default(), 0);

    // Control: with the signing key trusted the same call succeeds and caches.
    let ok = compile_sealed_trusting(&p, SRC, &cache, &key, &key.trusted(), stand_in);
    assert!(matches!(ok, Ok((_, CacheOutcome::Miss(_)))), "{ok:?}");
    let file = cache.dir().join(format!("{}.wasm", Cache::key(&p)));
    assert!(file.exists());
    std::fs::remove_file(&file).unwrap();

    for trust in [TrustedKeys::empty(), other.trusted()] {
        let r = compile_sealed_trusting(&p, SRC, &cache, &key, &trust, stand_in);
        assert!(matches!(r, Err(SealError::BadSignature)), "{r:?}");
        assert!(!file.exists(), "an unverified module must not be cached");
    }
}

#[test]
fn tampered_cache_file_is_rejected_and_removed() {
    let key = SigningKey::generate();
    let cache = Cache::new(tmp("tamper"));
    let p = plan(SRC, &["echo", "hi"], Grants::default(), 0);
    run(&p, SRC, &cache, &key);
    let file = cache.dir().join(format!("{}.wasm", Cache::key(&p)));
    let mut bytes = std::fs::read(&file).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(&file, &bytes).unwrap();
    match cache.get(&p, &key.trusted()) {
        Lookup::Miss(MissReason::Rejected(why)) => assert!(!why.is_empty()),
        _ => panic!("tampered entry must be rejected"),
    }
    assert!(!file.exists(), "rejected entry must be deleted");
    // And the next run recompiles and re-caches.
    let (_, o) = run(&p, SRC, &cache, &key);
    assert_eq!(o, CacheOutcome::Miss(MissReason::Absent));
}

#[test]
fn wrongly_keyed_cache_entry_is_rejected_and_removed() {
    let cache = Cache::new(tmp("wrongkey"));
    let p = plan(SRC, &["echo", "hi"], Grants::default(), 0);
    run(&p, SRC, &cache, &SigningKey::generate());
    let file = cache.dir().join(format!("{}.wasm", Cache::key(&p)));
    let (_, o) = run(&p, SRC, &cache, &SigningKey::generate());
    assert!(matches!(o, CacheOutcome::Miss(MissReason::Rejected(_))));
    assert!(file.exists(), "the recompiled entry replaced it");

    // An entry sealed for another plan, moved under this plan's key: rejected.
    let q = plan(SRC, &["echo", "other"], Grants::default(), 0);
    let key = SigningKey::generate();
    let other = seal(&q, SRC, stand_in(&q).unwrap(), &key).unwrap();
    std::fs::write(&file, other).unwrap();
    assert!(matches!(
        cache.get(&p, &key.trusted()),
        Lookup::Miss(MissReason::Rejected(_))
    ));
    assert!(!file.exists());
}

#[test]
fn concurrent_put_of_one_key_does_not_corrupt() {
    let key = SigningKey::generate();
    let cache = std::sync::Arc::new(Cache::new(tmp("concurrent")));
    let p = plan(SRC, &["echo", "hi"], Grants::default(), 0);
    let (_, sealed_module) = sealed(&key);
    let trust = key.trusted();
    let mut handles = vec![];
    for _ in 0..8 {
        let (c, p, m, t) = (
            cache.clone(),
            p.clone(),
            sealed_module.clone(),
            trust.clone(),
        );
        handles.push(std::thread::spawn(move || {
            for _ in 0..25 {
                c.put(&p, &m).unwrap();
                // A reader never sees a torn entry.
                match c.get(&p, &t) {
                    Lookup::Hit(b) => assert_eq!(b, m),
                    Lookup::Miss(MissReason::Absent) => {}
                    Lookup::Miss(MissReason::Rejected(r)) => panic!("torn entry: {r}"),
                }
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    match cache.get(&p, &trust) {
        Lookup::Hit(b) => assert_eq!(b, sealed_module),
        _ => panic!("entry missing after concurrent puts"),
    }
    let leftovers: Vec<_> = std::fs::read_dir(cache.dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn grants_change_the_key_but_never_enter_a_module() {
    let g1 = Grants {
        read: vec!["/secret/alpha-input".into()],
        write: vec![],
        dynamic: false,
        native: vec![],
    };
    let g2 = Grants {
        read: vec![],
        write: vec!["/secret/beta-output".into()],
        dynamic: false,
        native: vec![],
    };
    let a = plan(SRC, &["echo", "hi"], g1, 0);
    let b = plan(SRC, &["echo", "hi"], g2, 0);
    assert_ne!(Cache::key(&a), Cache::key(&b));
    assert_ne!(a.normalized_sha256(), b.normalized_sha256());

    let key = SigningKey::generate();
    let cache = Cache::new(tmp("grants"));
    for (p, path) in [(&a, "/secret/alpha-input"), (&b, "/secret/beta-output")] {
        let (m, o) = run(p, SRC, &cache, &key);
        assert_eq!(o, CacheOutcome::Miss(MissReason::Absent));
        assert!(
            !m.windows(path.len()).any(|w| w == path.as_bytes()),
            "{path} appears in the module"
        );
    }
}

/// Second review, non-blocking 1: the cache key covers the interface text,
/// so a module built against another WIT is never served.
#[test]
fn cache_key_changes_with_the_interface_text() {
    let p = plan(SRC, &["echo", "hi"], Grants::default(), 0);
    let one = "package kapsel:shell@0.1.0;\ninterface host { site: func(); }\n";
    let two = "package kapsel:shell@0.1.0;\ninterface host { }\n";
    let b = kapsel_compile::BUILD_ID;
    assert_ne!(Cache::key_for(&p, one, b), Cache::key_for(&p, two, b));
    assert_eq!(Cache::key_for(&p, one, b), Cache::key_for(&p, one, b));
    assert_eq!(
        Cache::key(&p),
        Cache::key_for(&p, kapsel_compile::SHELL_WIT, b)
    );
}

/// Fourth review, item 2: the cache key covers the compiler build identity,
/// so two compiler builds with the same package version and WIT never share
/// a cached module.
#[test]
fn cache_key_changes_with_the_compiler_build() {
    let p = plan(SRC, &["echo", "hi"], Grants::default(), 0);
    let wit = kapsel_compile::SHELL_WIT;
    let other = "0".repeat(64);
    assert_ne!(
        Cache::key_for(&p, wit, kapsel_compile::BUILD_ID),
        Cache::key_for(&p, wit, &other)
    );
    // The identity is a sha256 in hex, made by the build script.
    assert_eq!(kapsel_compile::BUILD_ID.len(), 64);
    assert!(
        kapsel_compile::BUILD_ID
            .bytes()
            .all(|c| c.is_ascii_hexdigit())
    );
    assert_eq!(
        Cache::key(&p),
        Cache::key_for(&p, wit, kapsel_compile::BUILD_ID)
    );
}

/// Second review, non-blocking 2: `verify` refuses a module sealed by a
/// trusted key for another compiler version or another WIT version.
#[test]
fn verify_refuses_another_compiler_or_wit_version() {
    let key = SigningKey::generate();
    let p = plan(SRC, &["echo", "hi"], Grants::default(), 0);
    let module = stand_in(&p).unwrap();
    let ok = seal_as(&p, SRC, module.clone(), &key, COMPILER_VERSION, WIT_VERSION).unwrap();
    assert!(verify(&ok, &p.normalized_sha256(), &key.trusted()).is_ok());
    for (version, wit, what) in [
        ("0.0.1-other", WIT_VERSION, "tool version"),
        (COMPILER_VERSION, "kapsel:shell@9.9.9", "wit parameter"),
    ] {
        let m = seal_as(&p, SRC, module.clone(), &key, version, wit).unwrap();
        match verify(&m, &p.normalized_sha256(), &key.trusted()) {
            Err(SealError::Attestation(msg)) => assert!(msg.contains(what), "{msg}"),
            other => panic!("{version} {wit}: {other:?}"),
        }
    }
}

/// A signature is not validation: a module sealed with the trusted key for
/// this plan's hash, but compiled from another plan, is not served from the
/// cache. The run compiles afresh and replaces it.
#[test]
fn a_cached_module_that_does_not_match_its_plan_is_not_served() {
    let key = SigningKey::generate();
    let cache = Cache::new(tmp("cache-foreign"));
    let echo = |word| {
        let mut p = plan(SRC, &["echo", word], Grants::default(), 0);
        let PStage::Call(c) = &mut p.body[0].first.stages[0] else {
            unreachable!()
        };
        c.tool = Some(kapsel_plan::Tool::Builtin("echo".into()));
        p
    };
    let (p, q) = (echo("hi"), echo("other"));

    // Control: the plan's own module is a hit the second time.
    let (own, o) = compile_sealed(&p, SRC, &cache, &key).unwrap();
    assert_eq!(o, CacheOutcome::Miss(MissReason::Absent));
    let (m, o) = compile_sealed(&p, SRC, &cache, &key).unwrap();
    assert_eq!((&m, o), (&own, CacheOutcome::Hit));

    let foreign = kapsel_compile::compile(&q.normalized()).unwrap();
    let sealed = seal(&p, SRC, foreign, &key).unwrap();
    // The seal itself is in order.
    verify(&sealed, &p.normalized_sha256(), &key.trusted()).unwrap();
    cache.put(&p, &sealed).unwrap();

    let (m, o) = compile_sealed(&p, SRC, &cache, &key).unwrap();
    assert!(
        matches!(&o, CacheOutcome::Miss(MissReason::Rejected(why)) if why.contains("other")),
        "{o:?}"
    );
    assert_ne!(m, sealed);
    let (again, o) = compile_sealed(&p, SRC, &cache, &key).unwrap();
    assert_eq!((again, o), (m, CacheOutcome::Hit));
}
