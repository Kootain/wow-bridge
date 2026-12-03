use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use tracing::warn;
use tracing_subscriber::fmt::writer::MakeWriterExt;
use tracing_subscriber::EnvFilter;

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
const LOG_FILE_NAME: &str = "wow-bridge-daemon.log";
const OLD_LOG_FILE_NAME: &str = "wow-bridge-daemon.old.log";

/// Resolve the daemon log directory next to `daemon.json`.
pub fn resolve_log_dir(discovery_path: &Path) -> PathBuf {
    discovery_path
        .parent()
        .map(|p| p.join("logs"))
        .unwrap_or_else(|| PathBuf::from("logs"))
}

#[derive(Clone)]
struct RotatingFileMakeWriter {
    inner: Arc<Mutex<RotatingFileState>>,
}

struct RotatingFileState {
    dir: PathBuf,
    file: File,
    written: u64,
}

impl RotatingFileMakeWriter {
    fn open(dir: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let path = dir.join(LOG_FILE_NAME);
        let written = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(RotatingFileState { dir, file, written })),
        })
    }
}

struct LockedLogWriter {
    inner: Arc<Mutex<RotatingFileState>>,
}

impl Write for LockedLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut st = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("log mutex poisoned"))?;
        if st.written + (buf.len() as u64) > MAX_LOG_BYTES {
            let cur = st.dir.join(LOG_FILE_NAME);
            let old = st.dir.join(OLD_LOG_FILE_NAME);
            let _ = st.file.flush();
            let _ = fs::remove_file(&old);
            let _ = fs::rename(&cur, &old);
            if let Ok(fresh) = OpenOptions::new().create(true).append(true).open(&cur) {
                st.file = fresh;
                st.written = 0;
            }
        }
        let n = st.file.write(buf)?;
        st.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Ok(mut st) = self.inner.lock() {
            st.file.flush()?;
        }
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for RotatingFileMakeWriter {
    type Writer = LockedLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        LockedLogWriter {
            inner: Arc::clone(&self.inner),
        }
    }
}

/// Initialize structured tracing to both stderr and a size-rotated log file in `log_dir`.
pub fn init_logging(level: &str, log_dir: Option<&Path>) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(format!(
            "wb_daemon={level},wb_ipc={level},wb_capture={level},wb_input={level},wb_tray={level},info"
        ))
    });

    if let Some(dir) = log_dir {
        if let Ok(file_writer) = RotatingFileMakeWriter::open(dir.to_path_buf()) {
            let combined = io::stderr.and(file_writer);
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_target(true)
                .with_writer(combined)
                .try_init();
            return;
        }
    }

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .try_init();
}

/// Open the daemon log directory in the OS file manager (`explorer` / `open` / `xdg-open`).
pub fn open_logs_folder(dir: &Path) {
    let _ = fs::create_dir_all(dir);

    #[cfg(target_os = "windows")]
    let res = Command::new("explorer.exe").arg(dir).spawn();

    #[cfg(target_os = "macos")]
    let res = Command::new("open").arg(dir).spawn();

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let res = Command::new("xdg-open").arg(dir).spawn();

    if let Err(e) = res {
        warn!(dir = %dir.display(), error = %e, "failed to open logs directory");
    }
}
