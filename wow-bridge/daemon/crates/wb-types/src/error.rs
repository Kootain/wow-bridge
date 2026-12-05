use thiserror::Error;

/// Unified error type across all `wow-bridge` daemon crates.
#[derive(Debug, Error)]
pub enum WbError {
    #[error("permission denied: {0}")]
    PermissionDenied(String),

    #[error("unsupported platform: {0}")]
    UnsupportedPlatform(String),

    #[error("capture region out of bounds: {0}")]
    CaptureOutOfBounds(String),

    /// A streaming backend has not delivered a new image since the previous poll.
    #[error("waiting for a new capture frame")]
    CapturePending,

    #[error("transient capture failure: {0}")]
    CaptureTransient(String),

    #[error("invalid uplink command line: {0}")]
    InvalidUplinkLine(String),

    #[error("uplink disabled (daemon is in ReadOnly mode)")]
    UplinkDisabled,

    #[error("uplink aborted mid-flight: {0}")]
    UplinkAborted(String),

    #[error("protocol decode error: {0}")]
    Protocol(String),

    #[error("ipc error: {0}")]
    Ipc(String),

    #[error("tray error: {0}")]
    Tray(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

pub type WbResult<T> = Result<T, WbError>;
