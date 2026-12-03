use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Unified error codes returned in `ServerMsg::ExtResp::error_code`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DomainErrorCode {
    CoreHubUnavailable,
    DomainNotLoaded,
    CapabilityNotActive,
    UnknownChannel,
    InvalidParams,
    CacheMiss,
    WriteLockTimeout,
    KillSwitchTriggered,
    ReadonlyMode,
    TimeoutUncertain,
    AddonError,
    NoHandler,
    Unreadable,
    Busy,
    Rejected,
    Expired,
    InternalError,
}

impl DomainErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CoreHubUnavailable => "CORE_HUB_UNAVAILABLE",
            Self::DomainNotLoaded => "DOMAIN_NOT_LOADED",
            Self::CapabilityNotActive => "CAPABILITY_NOT_ACTIVE",
            Self::UnknownChannel => "UNKNOWN_CHANNEL",
            Self::InvalidParams => "INVALID_PARAMS",
            Self::CacheMiss => "CACHE_MISS",
            Self::WriteLockTimeout => "WRITE_LOCK_TIMEOUT",
            Self::KillSwitchTriggered => "KILL_SWITCH_TRIGGERED",
            Self::ReadonlyMode => "READONLY_MODE",
            Self::TimeoutUncertain => "TIMEOUT_UNCERTAIN",
            Self::AddonError => "ADDON_ERROR",
            Self::NoHandler => "NO_HANDLER",
            Self::Unreadable => "UNREADABLE",
            Self::Busy => "BUSY",
            Self::Rejected => "REJECTED",
            Self::Expired => "EXPIRED",
            Self::InternalError => "INTERNAL_ERROR",
        }
    }
}

impl std::fmt::Display for DomainErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Typed domain error carrying a stable wire error code and human-readable message.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{code}: {message}")]
pub struct DomainError {
    pub code: DomainErrorCode,
    pub message: String,
}

impl DomainError {
    pub fn new(code: DomainErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}
