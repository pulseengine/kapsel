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
            create_private(dir)?;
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

/// A folder of kapsel's and the variable that puts it where it is.
pub type Dir = (PathBuf, &'static str);

/// Creates each of `own` (the run's key and module cache directories) and of
/// `later` (those a later run trusts, [`default_dirs`]) that does not exist,
/// with mode 0700; an existing one is left as it is. Called before a run
/// starts, used or not (`--key FILE`, `--no-cache`): the run's denial of them is
/// then also by the identity of existing directories, recorded when the session
/// starts. So it is an error if one cannot be created, or if its name holds
/// something that leads to no folder.
///
/// One of `later` may stay missing where kapsel may not write: the run, the
/// same process, cannot create it there either. It has no command that changes
/// a folder's mode, and existing folders on the way are denied by identity.
pub fn create_dirs(own: &[Dir], later: &[Dir]) -> Result<(), SealError> {
    let dirs = own.iter().map(|d| (d, false));
    for ((dir, var), may_miss) in dirs.chain(later.iter().map(|d| (d, true))) {
        match create_dir(dir) {
            Err(e) if !(may_miss && not_writable(dir, &e)) => {
                let why = match e.kind() {
                    std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::NotFound => {
                        "it or a folder above it is a link to nothing, or no folder".to_string()
                    }
                    _ => e.to_string(),
                };
                let need = if may_miss { "read" } else { "read and write" };
                let text = format!(
                    "{}: {why}; repair it, or set {var} to a folder kapsel may {need}",
                    dir.display()
                );
                return Err(std::io::Error::new(e.kind(), text).into());
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether creating `dir` failed with `e` because kapsel may not write to the
/// folder where the missing part begins. False if anything on the way cannot
/// be looked at, or is a link to nothing or a file.
pub(crate) fn not_writable(dir: &Path, e: &std::io::Error) -> bool {
    use std::io::ErrorKind as K;
    if !matches!(e.kind(), K::PermissionDenied | K::ReadOnlyFilesystem) {
        return false;
    }
    for (n, a) in dir.ancestors().enumerate() {
        match std::fs::symlink_metadata(a) {
            Err(e) if e.kind() == K::NotFound => {}
            Err(_) => return false,
            // `dir` itself exists: the error was another one.
            Ok(_) => return n > 0 && std::fs::metadata(a).is_ok_and(|m| m.is_dir()),
        }
    }
    false
}

fn create_dir(dir: &Path) -> std::io::Result<()> {
    let absent = matches!(std::fs::symlink_metadata(dir),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    if absent {
        create_private(dir)?;
    }
    if !std::fs::metadata(dir)?.is_dir() {
        return Err(std::io::ErrorKind::NotADirectory.into());
    }
    Ok(())
}

/// Which of its folders a run uses: the key folder not with `--key FILE`,
/// the cache folder not with `--no-cache`.
#[derive(Debug, Clone, Copy)]
pub struct Uses {
    pub keys: bool,
    pub cache: bool,
}

/// Creates `dir` with mode 0700 or, where the umask takes more away, less, so
/// that no umask makes a folder [`check_folders`] refuses, and with it the
/// folder it lies in if that is kapsel's own: `$KAPSEL_HOME` or
/// `~/.config/kapsel`. A `dir` that is itself named `kapsel` lies in a shared
/// folder such as `~/.cache`. Shared folders get the umask's mode. An existing
/// `dir` is no error.
pub(crate) fn create_private(dir: &Path) -> std::io::Result<()> {
    let parent = dir.parent();
    let shared = if dir.file_name().is_some_and(|n| n == "kapsel") {
        parent
    } else {
        parent.and_then(Path::parent)
    };
    if let Some(shared) = shared {
        std::fs::create_dir_all(shared)?;
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

/// Fails if others can write to a folder of kapsel's that this run uses:
/// `$KAPSEL_HOME` (without it, the `kapsel` folder that holds `keys`) and the
/// cache folder. Who can write there can put another key or another module in
/// place. The folders above these are not checked, and neither are access
/// control lists.
pub fn check_folders(uses: Uses) -> Result<(), SealError> {
    let Uses { keys, cache } = uses;
    let home = match kapsel_home() {
        Some(h) => (keys || cache).then_some(h),
        None if keys => keys_dir().parent().map(PathBuf::from),
        None => None,
    };
    if let Some(h) = home {
        check_folder(&h)?;
    }
    if cache {
        check_folder(&cache_dir())?;
    }
    Ok(())
}

/// A missing folder passes: kapsel creates it for its user only.
fn check_folder(dir: &Path) -> Result<(), SealError> {
    let md = match std::fs::metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        r => r?,
    };
    let refuse = |why: String| {
        Err(SealError::InsecureFolder(format!(
            "{}: {why}",
            dir.display()
        )))
    };
    let me = rustix::process::geteuid().as_raw();
    // root can write anywhere, so its folders are no worse than one's own.
    if md.uid() != me && md.uid() != 0 {
        return refuse(format!(
            "owned by uid {}, not by the current user (uid {me})",
            md.uid()
        ));
    }
    let mode = md.permissions().mode() & 0o777;
    if mode & 0o022 != 0 {
        return refuse(format!(
            "writable by group or others (mode {mode:03o}); if only you should write there, run: \
             chmod go-w '{}'",
            dir.display()
        ));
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
    own_dirs()[0].0.clone()
}

/// `$KAPSEL_HOME/cache`, else `$XDG_CACHE_HOME/kapsel`, else
/// `~/.cache/kapsel`.
pub fn cache_dir() -> PathBuf {
    own_dirs()[1].0.clone()
}

/// [`keys_dir`] and [`cache_dir`].
pub fn own_dirs() -> [Dir; 2] {
    if let Some(h) = kapsel_home() {
        return [
            (h.join("keys"), "KAPSEL_HOME"),
            (h.join("cache"), "KAPSEL_HOME"),
        ];
    }
    let base = |var, default| match xdg(var) {
        Some(d) => (d, var),
        None => (home().join(default), "HOME"),
    };
    let (config, c) = base("XDG_CONFIG_HOME", ".config");
    let (cache, h) = base("XDG_CACHE_HOME", ".cache");
    [(config.join("kapsel/keys"), c), (cache.join("kapsel"), h)]
}

/// The default key and cache directories, under `$HOME` and under the XDG
/// directories when those are set, whatever `$KAPSEL_HOME` says. A run with
/// its own `$KAPSEL_HOME` must not reach these either: a later run without
/// `$KAPSEL_HOME` trusts what is there.
pub fn default_dirs() -> Vec<Dir> {
    let mut dirs = Vec::new();
    if let Some(h) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let h = PathBuf::from(h);
        dirs.push((h.join(".config/kapsel/keys"), "HOME"));
        dirs.push((h.join(".cache/kapsel"), "HOME"));
    }
    if let Some(c) = xdg("XDG_CONFIG_HOME") {
        dirs.push((c.join("kapsel/keys"), "XDG_CONFIG_HOME"));
    }
    if let Some(c) = xdg("XDG_CACHE_HOME") {
        dirs.push((c.join("kapsel"), "XDG_CACHE_HOME"));
    }
    dirs
}
