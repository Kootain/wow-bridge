//! Cross-platform atomic `daemon.json` discovery file & cryptographic 128-bit session token.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use wb_types::ipc::{DiscoveryInfo, DISCOVERY_ENV_VAR};
use wb_types::{WbError, WbResult};

/// Generate a cryptographically random 128-bit session token encoded as 32 lowercase hex chars.
pub fn generate_token_hex() -> WbResult<String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| WbError::Ipc(format!("CSPRNG token generation failed: {e}")))?;
    let mut out = String::with_capacity(32);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

/// Resolve the default platform discovery file path (`daemon.json`), respecting `WOW_BRIDGE_DISCOVERY_FILE`.
pub fn resolve_discovery_path() -> WbResult<PathBuf> {
    if let Ok(override_path) = env::var(DISCOVERY_ENV_VAR) {
        if !override_path.trim().is_empty() {
            return Ok(PathBuf::from(override_path));
        }
    }

    #[cfg(target_os = "windows")]
    {
        let base = env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|_| env::var("USERPROFILE").map(|h| PathBuf::from(h).join("AppData").join("Local")))
            .map_err(|_| WbError::Ipc("Cannot resolve LOCALAPPDATA for daemon.json".into()))?;
        Ok(base.join("wow-bridge").join("daemon.json"))
    }

    #[cfg(target_os = "macos")]
    {
        let home = env::var("HOME")
            .map(PathBuf::from)
            .map_err(|_| WbError::Ipc("Cannot resolve HOME for daemon.json".into()))?;
        Ok(home
            .join("Library")
            .join("Application Support")
            .join("wow-bridge")
            .join("daemon.json"))
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Ok(xdg) = env::var("XDG_RUNTIME_DIR") {
            if !xdg.trim().is_empty() {
                return Ok(PathBuf::from(xdg).join("wow-bridge").join("daemon.json"));
            }
        }
        let home = env::var("HOME")
            .map(PathBuf::from)
            .map_err(|_| WbError::Ipc("Cannot resolve HOME for daemon.json".into()))?;
        Ok(home.join(".cache").join("wow-bridge").join("daemon.json"))
    }
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// RAII guard that atomically writes `daemon.json` on creation and removes it on drop
/// ONLY if the file on disk still belongs to this `(pid, token)` instance.
#[derive(Debug)]
pub struct DiscoveryGuard {
    path: PathBuf,
    info: DiscoveryInfo,
    cleaned: bool,
}

impl DiscoveryGuard {
    pub fn write_atomic(path: PathBuf, info: DiscoveryInfo) -> WbResult<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
                set_dir_owner_only(parent)?;
            }
        }

        let json = serde_json::to_vec_pretty(&info)
            .map_err(|e| WbError::Ipc(format!("serialize daemon.json failed: {e}")))?;

        let tmp_name = format!(
            ".daemon.json.tmp.{}.{}",
            info.pid,
            &info.token[..8.min(info.token.len())]
        );
        let tmp_path = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(tmp_name);

        write_file_owner_only(&tmp_path, &json)?;

        // On Windows, `fs::rename` fails if destination exists on some filesystems; handle cleanly.
        if let Err(e) = fs::rename(&tmp_path, &path) {
            let _ = fs::remove_file(&path);
            fs::rename(&tmp_path, &path).map_err(|_| WbError::Io(e))?;
        }

        Ok(Self {
            path,
            info,
            cleaned: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn info(&self) -> &DiscoveryInfo {
        &self.info
    }

    pub fn cleanup(&mut self) {
        if self.cleaned {
            return;
        }
        self.cleaned = true;
        if let Ok(raw) = fs::read(&self.path) {
            if let Ok(on_disk) = serde_json::from_slice::<DiscoveryInfo>(&raw) {
                if on_disk.pid == self.info.pid && on_disk.token == self.info.token {
                    let _ = fs::remove_file(&self.path);
                }
            }
        }
    }
}

impl Drop for DiscoveryGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[cfg(unix)]
fn set_dir_owner_only(dir: &Path) -> WbResult<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_dir_owner_only(_dir: &Path) -> WbResult<()> {
    Ok(())
}

#[cfg(unix)]
fn write_file_owner_only(path: &Path, data: &[u8]) -> WbResult<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
fn write_file_owner_only(path: &Path, data: &[u8]) -> WbResult<()> {
    use std::io::Write;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(())
}
