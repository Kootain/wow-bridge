use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use wb_types::{WbError, WbResult};

/// OS-backed single-instance lock file located alongside `daemon.json`.
///
/// On Windows, opening with `share_mode(0)` acquires a kernel-enforced exclusive lock that
/// automatically releases even if the daemon crashes.
pub struct SingleInstanceLock {
    path: PathBuf,
    _file: File,
}

impl SingleInstanceLock {
    pub fn acquire_for_discovery(discovery_path: &Path) -> WbResult<Self> {
        let lock_path = discovery_path.with_extension("lock");
        Self::acquire(lock_path)
    }

    pub fn acquire(path: PathBuf) -> WbResult<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut file = open_exclusive(&path)?;
        let _ = file.set_len(0);
        let _ = writeln!(file, "{}", std::process::id());
        let _ = file.flush();

        Ok(Self { path, _file: file })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SingleInstanceLock {
    fn drop(&mut self) {
        // On Windows removing while open may fail until drop completes; best-effort cleanup.
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(target_os = "windows")]
fn open_exclusive(path: &Path) -> WbResult<File> {
    use std::os::windows::fs::OpenOptionsExt;

    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(0)
        .open(path)
        .map_err(|e| {
            WbError::Ipc(format!(
                "another wow-bridge-daemon instance is already running (lock '{}': {e})",
                path.display()
            ))
        })
}

#[cfg(not(target_os = "windows"))]
fn open_exclusive(path: &Path) -> WbResult<File> {
    // Non-Windows: create_new with stale-PID recovery if existing PID is gone.
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(f) => Ok(f),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            if let Ok(text) = fs::read_to_string(path) {
                if let Ok(pid) = text.trim().parse::<u32>() {
                    if !unix_pid_alive(pid) {
                        let _ = fs::remove_file(path);
                        return OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(path)
                            .map_err(WbError::Io);
                    }
                }
            }
            Err(WbError::Ipc(format!(
                "another wow-bridge-daemon instance is already running (lock '{}')",
                path.display()
            )))
        }
        Err(e) => Err(WbError::Io(e)),
    }
}

#[cfg(not(target_os = "windows"))]
fn unix_pid_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}
