//! Operator-owned snapshot. No project, RPC or plugin supplies the binary or pin.
use super::*;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

pub(super) struct Core {
    dir: tempfile::TempDir,
    _lock: std::fs::File,
    pub(super) digest: String,
}

impl Core {
    pub(super) fn load(path: &Path, pin: &str) -> Result<Self, String> {
        if !path.is_absolute()
            || pin.len() != 64
            || !pin
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err("expected absolute Codex Core path and SHA-256".into());
        }
        let mut input = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|e| e.to_string())?;
        let meta = input.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > 1024 * 1024 * 1024 {
            return Err("invalid Codex Core executable".into());
        }
        let dir = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .map_err(|e| e.to_string())?;
        // Keep systemd-tmpfiles from aging out a live snapshot.
        let lock = std::fs::File::open(dir.path()).map_err(|e| e.to_string())?;
        lock.try_lock().map_err(|e| e.to_string())?;
        let mut out =
            std::fs::File::create_new(dir.path().join("core")).map_err(|e| e.to_string())?;
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 65536];
        let mut remaining = meta.len();
        while remaining > 0 {
            let n = buffer.len().min(remaining as usize);
            input
                .read_exact(&mut buffer[..n])
                .map_err(|e| e.to_string())?;
            hash.update(&buffer[..n]);
            out.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
            remaining -= n as u64;
        }
        let digest = format!("{:x}", hash.finalize());
        if digest != pin {
            return Err("Codex Core digest mismatch".into());
        }
        out.set_permissions(std::fs::Permissions::from_mode(0o500))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            dir,
            digest,
            _lock: lock,
        })
    }

    pub(super) fn binary(&self) -> PathBuf {
        self.dir.path().join("core")
    }
}

impl Daemon {
    /// Call only at startup, before sharing the daemon with any clients.
    pub fn enable_codex(self: &mut Arc<Self>, path: &Path, pin: &str) -> Result<(), String> {
        let daemon = Arc::get_mut(self).ok_or("daemon already shared")?;
        daemon.codex = Some(Arc::new(Core::load(path, pin)?));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewed_bytes_survive_replacement() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("helper");
        std::fs::write(&path, b"reviewed").unwrap();
        let pin = format!("{:x}", Sha256::digest(b"reviewed"));
        let core = Core::load(&path, &pin).unwrap();
        std::fs::write(&path, b"changed").unwrap();
        assert_eq!(std::fs::read(core.binary()).unwrap(), b"reviewed");
        assert!(Core::load(&path, &pin).is_err());
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(core.binary(), &link).unwrap();
        assert!(Core::load(&link, &pin).is_err());
    }
}
