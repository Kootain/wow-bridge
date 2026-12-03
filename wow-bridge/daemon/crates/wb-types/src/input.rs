use serde::{Deserialize, Serialize};

use crate::capture::Region;
use crate::WbResult;

/// Daemon uplink safety gate mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UplinkMode {
    /// Physically blocks all keyboard/mouse injection (Scenario A: in-game assist).
    #[default]
    #[serde(rename = "readonly")]
    ReadOnly,
    /// Allows serialized, foreground-checked `/wb9` and hardware clicks (Scenario B: automation).
    Interactive,
}

/// Target for a two-stage hardware click inside the WoW client area.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ClickTarget {
    pub x_ratio: f32,
    pub y_ratio: f32,
    pub expected_client_rect: Region,
}

/// Allowed physical modifier keys for [`KeyPressSpec`] (no OS `Win`/`Meta`/`Cmd` keys).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyModifier {
    Shift,
    Ctrl,
    Alt,
}

pub const DEFAULT_KEY_HOLD_MS: u16 = 35;
pub const MAX_KEY_HOLD_MS: u16 = 500;
pub const DEFAULT_KEY_TTL_MS: u32 = 250;
pub const MAX_KEY_TTL_MS: u32 = 5000;

fn default_key_hold_ms() -> u16 {
    DEFAULT_KEY_HOLD_MS
}

/// Pure physical key-press specification (zero game semantics; validated against strict allowlist).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyPressSpec {
    pub key: String,
    #[serde(default)]
    pub modifiers: Vec<KeyModifier>,
    #[serde(default = "default_key_hold_ms")]
    pub hold_ms: u16,
}

/// Contract implemented by `wb-input` backends.
pub trait UplinkInjector: Send {
    fn injector_name(&self) -> &'static str;

    /// Type and submit a validated `/wb9 ...` command line.
    /// `check_ready` is invoked before opening chat, before every chunk, and before submitting.
    fn send_command_line(
        &mut self,
        line: &str,
        check_ready: &mut dyn FnMut() -> bool,
    ) -> WbResult<()>;

    /// Perform a validated left-click inside the WoW client area.
    fn click_client_ratio(
        &mut self,
        target: ClickTarget,
        check_ready: &mut dyn FnMut() -> bool,
    ) -> WbResult<()>;

    /// Perform a validated physical key press (with optional modifiers and bounded hold duration)
    /// into the foreground WoW window.
    fn press_key(
        &mut self,
        spec: &KeyPressSpec,
        check_ready: &mut dyn FnMut() -> bool,
    ) -> WbResult<()>;

    /// Returns true if the emergency kill-switch key (e.g., F10) is currently pressed.
    fn is_kill_switch_pressed(&self) -> bool;

    /// Release any held keys/mouse buttons immediately.
    fn release_all(&mut self);
}
