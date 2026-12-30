//! Files only connectd may read: keys and the device list.

use std::path::Path;

use anyhow::{Context, Result};
use zoomriya_keys::{SecretKey, secret::MeetSecret};

/// Writes a file readable by its owner only, whole or not at all.
pub fn write_private(file: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = file.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
    }
    let tmp = file.with_extension("new");
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, file).with_context(|| format!("writing {}", file.display()))?;
    Ok(())
}

/// Reads a secret for introductions ([`zoomriya_keys::secret`]), if there is one.
pub fn existing_secret(file: &Path) -> Result<Option<MeetSecret>> {
    match std::fs::read(file) {
        Ok(b) => {
            let bytes: [u8; 32] = b
                .as_slice()
                .try_into()
                .with_context(|| format!("{} isn't a secret of 32 bytes", file.display()))?;
            Ok(Some(MeetSecret::from_bytes(bytes)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", file.display())),
    }
}

/// Reads the box's own secret for introductions, or makes one the first time.
pub fn meet_secret(file: &Path) -> Result<MeetSecret> {
    if let Some(s) = existing_secret(file)? {
        return Ok(s);
    }
    let s = MeetSecret::generate().map_err(|e| anyhow::anyhow!("{e}"))?;
    write_private(file, &s.to_bytes())?;
    Ok(s)
}

/// Removes a file; one that is not there is fine.
pub fn remove(file: &Path) -> Result<()> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", file.display()))
        }
        _ => Ok(()),
    }
}

/// Reads the box's guest key, or makes one the first time.
pub fn guest_key(file: &Path) -> Result<zoomriya_keys::guest::GuestKey> {
    Ok(zoomriya_keys::guest::GuestKey::from_bytes(
        key(file)?.to_bytes(),
    ))
}

/// Makes a new guest key in place of the one in `file`.
pub fn new_guest_key(file: &Path) -> Result<zoomriya_keys::guest::GuestKey> {
    let bytes = SecretKey::generate().to_bytes();
    write_private(file, &bytes)?;
    Ok(zoomriya_keys::guest::GuestKey::from_bytes(bytes))
}

/// Reads an Ed25519 key, or makes one the first time.
pub fn key(file: &Path) -> Result<SecretKey> {
    match std::fs::read(file) {
        Ok(b) => {
            let bytes: [u8; 32] = b
                .as_slice()
                .try_into()
                .with_context(|| format!("{} isn't a key", file.display()))?;
            Ok(SecretKey::from_bytes(&bytes))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let k = SecretKey::generate();
            write_private(file, &k.to_bytes())?;
            Ok(k)
        }
        Err(e) => Err(e).with_context(|| format!("reading {}", file.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_stay_the_same() {
        let dir = tempfile::tempdir().expect("dir");
        let f = dir.path().join("k/box.key");
        let a = key(&f).expect("made");
        let b = key(&f).expect("read");
        assert_eq!(a.public(), b.public());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&f).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(&f, b"short").expect("write");
        assert!(key(&f).is_err());
    }
}
