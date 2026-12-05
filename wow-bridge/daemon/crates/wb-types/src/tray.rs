use serde::{Deserialize, Serialize};

use crate::input::UplinkMode;
use crate::proto::LaneDescriptor;
use crate::WbResult;

/// High-level daemon optical lock state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockState {
    #[default]
    Idle,
    Paused,
    Searching,
    Locked,
    Error,
}

/// 5 distinct visual states rendered on the Windows tray / macOS menu bar icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayIconState {
    Idle,
    Searching,
    LockedReadOnly,
    LockedInteractive,
    Error,
}

/// Connected IPC client summary shown in tray menu and status responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectedClientInfo {
    pub client_id: u64,
    pub client_name: String,
    pub sdk_version: String,
    pub namespaces: Vec<String>,
}

/// Immutable status snapshot pushed from `wb-daemon` to `wb-tray`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraySnapshot {
    pub lock_state: LockState,
    pub uplink_mode: UplinkMode,
    pub foreground_ok: bool,
    #[serde(default)]
    pub focus_on_command: bool,
    pub fps: f32,
    pub crc_pass_rate: f32,
    pub kbps: f32,
    pub frames_dropped: u64,
    pub active_lanes: Vec<LaneDescriptor>,
    pub clients: Vec<ConnectedClientInfo>,
    pub last_error: Option<String>,
}

impl Default for TraySnapshot {
    fn default() -> Self {
        Self {
            lock_state: LockState::Idle,
            uplink_mode: UplinkMode::ReadOnly,
            foreground_ok: false,
            focus_on_command: false,
            fps: 0.0,
            crc_pass_rate: 1.0,
            kbps: 0.0,
            frames_dropped: 0,
            active_lanes: Vec::new(),
            clients: Vec::new(),
            last_error: None,
        }
    }
}

impl TraySnapshot {
    pub fn icon_state(&self) -> TrayIconState {
        match self.lock_state {
            LockState::Idle | LockState::Paused => TrayIconState::Idle,
            LockState::Searching => TrayIconState::Searching,
            LockState::Error => TrayIconState::Error,
            LockState::Locked => match self.uplink_mode {
                UplinkMode::ReadOnly => TrayIconState::LockedReadOnly,
                UplinkMode::Interactive => TrayIconState::LockedInteractive,
            },
        }
    }
}

/// User actions triggered from the system tray / menu bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayCommand {
    TogglePause,
    ForceRelocate,
    SetUplinkMode(UplinkMode),
    SetFocusOnCommand(bool),
    SyncManifest,
    OpenLogs,
    Quit,
}

/// Contract implemented by `wb-tray`.
pub trait TrayController: Send {
    fn update(&mut self, snapshot: TraySnapshot) -> WbResult<()>;
    fn shutdown(&mut self);
}
