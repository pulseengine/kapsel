//! Signing and trusted keys.
//!
//! Local development: an Ed25519 key pair under `$KAPSEL_HOME/keys/` (default
//! `~/.config/kapsel/keys/`), created on first use with mode 0600 for the
//! secret key. `--key FILE` loads an explicit secret key. CI keyless signing
//! (sigil `--keyless`: ephemeral key, Fulcio certificate, Rekor entry) is a
//! seam only: `SigningKey::keyless` exists behind the `keyless` feature and
//! returns `SealError::KeylessUnavailable` until sigil's keyless path is
//! wired in (needs the `wsc` `async` feature and an OIDC token in CI).

use crate::SealError;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use wsc::{KeyPair, PublicKey, PublicKeySet, SecretKey};

const SECRET_NAME: &str = "kapsel.key";
const PUBLIC_NAME: &str = "kapsel.pub";

/// The names of the key files in [`keys_dir`]: the secret key and its
/// public half.
pub const KEY_FILES: [&str; 2] = [SECRET_NAME, PUBLIC_NAME];

pub struct SigningKey {
    pub(crate) pair: KeyPair,
}

impl SigningKey {
    pub fn generate() -> Self {
        SigningKey {
            pair: KeyPair::generate(),
        }
    }

    /// Loads a secret key file (as written by [`SigningKey::write`]). The
    /// file must be a regular file that only its owner can read or write
    /// (mode 0600 or narrower); anything wider is refused, not trusted.
    pub fn from_file(path: &Path) -> Result<Self, SealError> {
        check_key_file(path)?;
        let sk = SecretKey::from_file(path).map_err(|e| SealError::Key(e.to_string()))?;
        let pk = PublicKey {
            pk: sk.sk.public_key(),
            key_id: None,
        };
        Ok(SigningKey {
            pair: KeyPair { pk, sk },
        })
    }

    /// Writes the secret key (mode 0600) to `secret` and the public key to
    /// `public` in sigil's raw format, which is what `wsc verify -K` reads.
    pub fn write(&self, secret: &Path, public: &Path) -> Result<(), SealError> {
        self.pair
            .sk
            .to_file(secret)
            .map_err(|e| SealError::Key(e.to_string()))?;
        self.pair
            .pk
            .to_file(public)
            .map_err(|e| SealError::Key(e.to_string()))?;
        Ok(())
    }

    pub fn public_pem(&self) -> String {
        self.pair.pk.to_pem()
    }

    /// The key pair kept under `dir` (usually [`keys_dir`]), created on first
    /// use: the directory with mode 0700, the secret key with mode 0600. A
    /// key directory writable by group or others is refused, as is a secret
    /// key file readable or writable by them.
    pub fn load_or_create(dir: &Path) -> Result<Self, SealError> {
        let secret = dir.join(SECRET_NAME);
        if std::fs::symlink_metadata(&secret).is_ok() {
            check_key_dir(dir)?;
            return Self::from_file(&secret);
        }
        if std::fs::symlink_metadata(dir).is_err() {
            if let Some(parent) = dir.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::DirBuilder::new().mode(0o700).create(dir)?;
        }
        check_key_dir(dir)?;
        let key = Self::generate();
        key.write(&secret, &dir.join(PUBLIC_NAME))?;
        Ok(key)
    }

    /// The trust set containing only this key's public half.
    pub fn trusted(&self) -> TrustedKeys {
        let mut t = TrustedKeys::empty();
        t.add(self.pair.pk.clone());
        t
    }

    /// Seam for CI keyless signing. Not implemented.
    #[cfg(feature = "keyless")]
    pub fn keyless() -> Result<Self, SealError> {
        Err(SealError::KeylessUnavailable)
    }
}

/// Public keys whose signatures [`crate::verify`] accepts.
#[derive(Clone)]
pub struct TrustedKeys {
    pub(crate) set: PublicKeySet,
}

impl TrustedKeys {
    pub fn empty() -> Self {
        TrustedKeys {
            set: PublicKeySet::empty(),
        }
    }

    pub(crate) fn add(&mut self, pk: PublicKey) {
        let _ = self.set.insert(pk);
    }

    /// Adds a PEM or DER public key file.
    pub fn add_file(&mut self, path: &Path) -> Result<(), SealError> {
        let bytes = std::fs::read(path)?;
        let pk = match std::str::from_utf8(&bytes) {
            Ok(s) if s.contains("BEGIN") => PublicKey::from_pem(s),
            // sigil's raw format (`wsc keygen`): 0x01 then the 32 key bytes.
            _ if bytes.first() == Some(&0x01) => PublicKey::from_bytes(&bytes),
            _ => PublicKey::from_der(&bytes),
        }
        .map_err(|e| SealError::Key(e.to_string()))?;
        self.add(pk);
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.set.len()
    }

    pub fn is_empty(&self) -> bool {
        self.set.is_empty()
    }
}

/// Creates the key directory (mode 0700, its parents as needed) and the
/// module cache directory when they do not exist; an existing one is left
/// as it is. Called before a run starts, whether or not the key directory
/// will be used (`--key FILE`): the run's denial of both is then also by
/// the identity of existing directories, recorded when the session starts.
pub fn create_dirs(keys: &Path, cache: &Path) -> Result<(), SealError> {
    let absent = |p: &Path| {
        matches!(std::fs::symlink_metadata(p),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound)
    };
    if absent(keys) {
        if let Some(parent) = keys.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::DirBuilder::new().mode(0o700).create(keys) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
    }
    if absent(cache) {
        std::fs::create_dir_all(cache)?;
    }
    Ok(())
}

/// Fails unless `md` belongs to the user kapsel runs as: a key directory
/// or key file owned by another user is not trusted.
fn check_owner(path: &Path, md: &std::fs::Metadata, what: &str) -> Result<(), SealError> {
    let me = rustix::process::geteuid().as_raw();
    if md.uid() != me {
        return Err(SealError::InsecureKey(format!(
            "{}: {what} is owned by uid {}, not by the current user (uid {me})",
            path.display(),
            md.uid()
        )));
    }
    Ok(())
}

/// The key directory: a directory owned by the current user and not
/// writable by group or others.
fn check_key_dir(dir: &Path) -> Result<(), SealError> {
    let md = std::fs::metadata(dir)?;
    if !md.is_dir() {
        return Err(SealError::InsecureKey(format!(
            "{}: not a directory",
            dir.display()
        )));
    }
    check_owner(dir, &md, "key directory")?;
    let mode = md.permissions().mode() & 0o777;
    if mode & 0o022 != 0 {
        return Err(SealError::InsecureKey(format!(
            "{}: key directory is writable by group or others (mode {mode:03o}); \
             expected 0700",
            dir.display()
        )));
    }
    Ok(())
}

/// The secret key file: a regular file owned by the current user, mode
/// 0600 or narrower.
fn check_key_file(path: &Path) -> Result<(), SealError> {
    let md = std::fs::metadata(path)?;
    if !md.is_file() {
        return Err(SealError::InsecureKey(format!(
            "{}: not a regular file",
            path.display()
        )));
    }
    check_owner(path, &md, "secret key")?;
    let mode = md.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(SealError::InsecureKey(format!(
            "{}: secret key is readable or writable by group or others (mode {mode:03o}); \
             expected 0600",
            path.display()
        )));
    }
    Ok(())
}

/// `$KAPSEL_HOME` if set and non-empty.
fn kapsel_home() -> Option<PathBuf> {
    std::env::var_os("KAPSEL_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `$XDG_CONFIG_HOME` or `$XDG_CACHE_HOME` when set to an absolute path. The
/// XDG Base Directory spec says a relative value is invalid and is ignored.
fn xdg(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// `$KAPSEL_HOME/keys`, else `$XDG_CONFIG_HOME/kapsel/keys`, else
/// `~/.config/kapsel/keys`.
pub fn keys_dir() -> PathBuf {
    match kapsel_home() {
        Some(h) => h.join("keys"),
        None => xdg("XDG_CONFIG_HOME")
            .unwrap_or_else(|| home().join(".config"))
            .join("kapsel/keys"),
    }
}

/// `$KAPSEL_HOME/cache`, else `$XDG_CACHE_HOME/kapsel`, else
/// `~/.cache/kapsel`.
pub fn cache_dir() -> PathBuf {
    match kapsel_home() {
        Some(h) => h.join("cache"),
        None => xdg("XDG_CACHE_HOME")
            .unwrap_or_else(|| home().join(".cache"))
            .join("kapsel"),
    }
}

/// The default key and cache directories, under `$HOME` and under the XDG
/// directories when those are set, whatever `$KAPSEL_HOME` says. A run with
/// its own `$KAPSEL_HOME` must not reach these either: a later run without
/// `$KAPSEL_HOME` trusts what is there.
pub fn default_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(h) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let h = PathBuf::from(h);
        dirs.push(h.join(".config/kapsel/keys"));
        dirs.push(h.join(".cache/kapsel"));
    }
    if let Some(c) = xdg("XDG_CONFIG_HOME") {
        dirs.push(c.join("kapsel/keys"));
    }
    if let Some(c) = xdg("XDG_CACHE_HOME") {
        dirs.push(c.join("kapsel"));
    }
    dirs.dedup();
    dirs
}
