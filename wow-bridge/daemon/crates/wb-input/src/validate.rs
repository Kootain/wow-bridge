use wb_types::capture::Region;
use wb_types::input::{
    ClickTarget, KeyModifier, KeyPressSpec, DEFAULT_KEY_HOLD_MS, MAX_KEY_HOLD_MS,
};
use wb_types::{WbError, WbResult};

/// Exact required slash-command prefix (trailing space mandatory).
pub const REQUIRED_PREFIX: &str = "/wb9 ";

/// Maximum allowed command length in UTF-8 bytes (leaves headroom under WoW's 255-byte chat limit).
pub const MAX_COMMAND_BYTES: usize = 250;

/// Maximum number of Unicode scalar values typed per chunk between `check_ready()` polls.
pub const DEFAULT_CHUNK_CHARS: usize = 8;

/// Default left mouse button hold duration in milliseconds (60-80ms window).
pub const DEFAULT_CLICK_HOLD_MS: u64 = 70;

/// Validate an uplink command line before any OS input API is touched.
///
/// Enforced uniformly across Windows, macOS, and `MockInjector`.
pub fn validate_command_line(line: &str) -> WbResult<()> {
    if !line.starts_with(REQUIRED_PREFIX) {
        return Err(WbError::InvalidUplinkLine(format!(
            "command must start with '{REQUIRED_PREFIX}'"
        )));
    }

    if line.len() > MAX_COMMAND_BYTES {
        return Err(WbError::InvalidUplinkLine(format!(
            "command length {} exceeds maximum {} bytes",
            line.len(),
            MAX_COMMAND_BYTES
        )));
    }

    if line[REQUIRED_PREFIX.len()..].trim().is_empty() {
        return Err(WbError::InvalidUplinkLine(
            "command body after '/wb9 ' cannot be empty".into(),
        ));
    }

    for ch in line.chars() {
        let code = ch as u32;
        if code < 0x20 || code == 0x7F || ch.is_control() {
            return Err(WbError::InvalidUplinkLine(format!(
                "control character U+{code:04X} is forbidden"
            )));
        }
        if ch == '|' {
            return Err(WbError::InvalidUplinkLine(
                "pipe character '|' (WoW chat escape) is forbidden".into(),
            ));
        }
    }

    Ok(())
}

/// Validate a click target and resolve it into absolute screen coordinates strictly inside
/// `target.expected_client_rect`.
pub fn validate_click_target(target: ClickTarget) -> WbResult<(i32, i32)> {
    if !target.x_ratio.is_finite() || target.x_ratio <= 0.0 || target.x_ratio >= 1.0 {
        return Err(WbError::InvalidUplinkLine(format!(
            "click x_ratio {} must be strictly within (0.0, 1.0)",
            target.x_ratio
        )));
    }

    if !target.y_ratio.is_finite() || target.y_ratio <= 0.0 || target.y_ratio >= 1.0 {
        return Err(WbError::InvalidUplinkLine(format!(
            "click y_ratio {} must be strictly within (0.0, 1.0)",
            target.y_ratio
        )));
    }

    let rect = target.expected_client_rect;
    if rect.width == 0 || rect.height == 0 {
        return Err(WbError::InvalidUplinkLine(format!(
            "expected_client_rect must have non-zero size, got {}x{}",
            rect.width, rect.height
        )));
    }

    let max_dx = (rect.width - 1) as i64;
    let max_dy = (rect.height - 1) as i64;
    let dx = (f64::from(rect.width) * f64::from(target.x_ratio))
        .round()
        .clamp(0.0, max_dx as f64) as i64;
    let dy = (f64::from(rect.height) * f64::from(target.y_ratio))
        .round()
        .clamp(0.0, max_dy as f64) as i64;

    let abs_x = i64::from(rect.x)
        .checked_add(dx)
        .and_then(|v| i32::try_from(v).ok())
        .ok_or_else(|| WbError::InvalidUplinkLine("click x coordinate overflow".into()))?;
    let abs_y = i64::from(rect.y)
        .checked_add(dy)
        .and_then(|v| i32::try_from(v).ok())
        .ok_or_else(|| WbError::InvalidUplinkLine("click y coordinate overflow".into()))?;

    Ok((abs_x, abs_y))
}

/// Split `line` into chunks of at most `max_chars` Unicode scalar values.
pub fn split_chunks(line: &str, max_chars: usize) -> Vec<&str> {
    let chunk_size = max_chars.max(1);
    let mut chunks = Vec::new();
    let mut start = 0usize;
    let mut count = 0usize;

    for (byte_idx, _) in line.char_indices() {
        if count == chunk_size {
            chunks.push(&line[start..byte_idx]);
            start = byte_idx;
            count = 0;
        }
        count += 1;
    }

    if start < line.len() {
        chunks.push(&line[start..]);
    }

    chunks
}

/// Returns `true` when the live window client rectangle still matches `expected`.
///
/// Checking both position and size guarantees that neither a window resize nor a window move
/// between planning and clicking can send a hardware click to the wrong coordinate.
pub fn client_rects_match(actual: Region, expected: Region) -> bool {
    actual == expected
}

/// Allowlisted physical key with platform hardware codes (PS/2 Set-1 scan code + macOS CGKeyCode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PhysicalKey {
    pub canonical: &'static str,
    pub win_scan: u16,
    pub win_extended: bool,
    pub mac_keycode: u16,
}

/// Validated physical key-press request ready for low-level OS dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedKeyPress {
    pub key: PhysicalKey,
    pub modifiers: Vec<KeyModifier>,
    pub hold_ms: u16,
}

/// Resolve a key name against the strict physical key allowlist.
/// Note: `F10` (reserved for Kill Switch) and OS `Win`/`Meta`/`Cmd` keys are intentionally excluded.
pub fn resolve_physical_key(name: &str) -> Option<PhysicalKey> {
    let norm = name.trim().to_ascii_lowercase();
    let (canonical, win_scan, win_extended, mac_keycode) = match norm.as_str() {
        // Digits
        "1" => ("1", 0x02, false, 0x12),
        "2" => ("2", 0x03, false, 0x13),
        "3" => ("3", 0x04, false, 0x14),
        "4" => ("4", 0x05, false, 0x15),
        "5" => ("5", 0x06, false, 0x17),
        "6" => ("6", 0x07, false, 0x16),
        "7" => ("7", 0x08, false, 0x1A),
        "8" => ("8", 0x09, false, 0x1C),
        "9" => ("9", 0x0A, false, 0x19),
        "0" => ("0", 0x0B, false, 0x1D),
        // Letters
        "q" => ("q", 0x10, false, 0x0C),
        "w" => ("w", 0x11, false, 0x0D),
        "e" => ("e", 0x12, false, 0x0E),
        "r" => ("r", 0x13, false, 0x0F),
        "t" => ("t", 0x14, false, 0x11),
        "y" => ("y", 0x15, false, 0x10),
        "u" => ("u", 0x16, false, 0x20),
        "i" => ("i", 0x17, false, 0x22),
        "o" => ("o", 0x18, false, 0x1F),
        "p" => ("p", 0x19, false, 0x23),
        "a" => ("a", 0x1E, false, 0x00),
        "s" => ("s", 0x1F, false, 0x01),
        "d" => ("d", 0x20, false, 0x02),
        "f" => ("f", 0x21, false, 0x03),
        "g" => ("g", 0x22, false, 0x05),
        "h" => ("h", 0x23, false, 0x04),
        "j" => ("j", 0x24, false, 0x26),
        "k" => ("k", 0x25, false, 0x28),
        "l" => ("l", 0x26, false, 0x25),
        "z" => ("z", 0x2C, false, 0x06),
        "x" => ("x", 0x2D, false, 0x07),
        "c" => ("c", 0x2E, false, 0x08),
        "v" => ("v", 0x2F, false, 0x09),
        "b" => ("b", 0x30, false, 0x0B),
        "n" => ("n", 0x31, false, 0x2D),
        "m" => ("m", 0x32, false, 0x2E),
        // Function keys (F10 intentionally omitted — reserved for emergency Kill Switch!)
        "f1" => ("f1", 0x3B, false, 0x7A),
        "f2" => ("f2", 0x3C, false, 0x78),
        "f3" => ("f3", 0x3D, false, 0x63),
        "f4" => ("f4", 0x3E, false, 0x76),
        "f5" => ("f5", 0x3F, false, 0x60),
        "f6" => ("f6", 0x40, false, 0x61),
        "f7" => ("f7", 0x41, false, 0x62),
        "f8" => ("f8", 0x42, false, 0x64),
        "f9" => ("f9", 0x43, false, 0x65),
        "f11" => ("f11", 0x57, false, 0x67),
        "f12" => ("f12", 0x58, false, 0x6F),
        // Common symbols
        "-" | "minus" => ("-", 0x0C, false, 0x1B),
        "=" | "equals" => ("=", 0x0D, false, 0x18),
        "[" => ("[", 0x1A, false, 0x21),
        "]" => ("]", 0x1B, false, 0x1E),
        "\\" => ("\\", 0x2B, false, 0x2A),
        ";" => (";", 0x27, false, 0x29),
        "'" => ("'", 0x28, false, 0x27),
        "`" | "grave" | "tilde" => ("`", 0x29, false, 0x32),
        "," => (",", 0x33, false, 0x2B),
        "." => (".", 0x34, false, 0x2F),
        "/" => ("/", 0x35, false, 0x2C),
        // Navigation & action keys
        "space" => ("space", 0x39, false, 0x31),
        "tab" => ("tab", 0x0F, false, 0x30),
        "enter" | "return" => ("enter", 0x1C, false, 0x24),
        "escape" | "esc" => ("escape", 0x01, false, 0x35),
        "backspace" => ("backspace", 0x0E, false, 0x33),
        "up" => ("up", 0x48, true, 0x7E),
        "down" => ("down", 0x50, true, 0x7D),
        "left" => ("left", 0x4B, true, 0x7B),
        "right" => ("right", 0x4D, true, 0x7C),
        "home" => ("home", 0x47, true, 0x73),
        "end" => ("end", 0x4F, true, 0x77),
        "pageup" | "pgup" => ("pageup", 0x49, true, 0x74),
        "pagedown" | "pgdn" => ("pagedown", 0x51, true, 0x79),
        "insert" | "ins" => ("insert", 0x52, true, 0x72),
        "delete" | "del" => ("delete", 0x53, true, 0x75),
        // Numpad
        "num0" => ("num0", 0x52, false, 0x52),
        "num1" => ("num1", 0x4F, false, 0x53),
        "num2" => ("num2", 0x50, false, 0x54),
        "num3" => ("num3", 0x51, false, 0x55),
        "num4" => ("num4", 0x4B, false, 0x56),
        "num5" => ("num5", 0x4C, false, 0x57),
        "num6" => ("num6", 0x4D, false, 0x58),
        "num7" => ("num7", 0x47, false, 0x59),
        "num8" => ("num8", 0x48, false, 0x5B),
        "num9" => ("num9", 0x49, false, 0x5C),
        "num+" => ("num+", 0x4E, false, 0x45),
        "num-" => ("num-", 0x4A, false, 0x4E),
        "num*" => ("num*", 0x37, false, 0x43),
        "num/" => ("num/", 0x35, true, 0x4B),
        "num." => ("num.", 0x53, false, 0x41),
        _ => return None,
    };
    Some(PhysicalKey {
        canonical,
        win_scan,
        win_extended,
        mac_keycode,
    })
}

/// Validate a [`KeyPressSpec`] against the strict key allowlist, bounded hold duration,
/// and forbidden OS danger shortcuts (`Alt+F4`, `Alt+Tab`, `Alt+Esc`, `Ctrl+Esc`, `Ctrl+Alt+Del`, `F10`).
pub fn validate_key_press(spec: &KeyPressSpec) -> WbResult<ValidatedKeyPress> {
    if spec.key.trim().eq_ignore_ascii_case("f10") {
        return Err(WbError::InvalidUplinkLine(
            "key 'f10' is reserved for the emergency hardware kill switch".into(),
        ));
    }
    let key = resolve_physical_key(&spec.key).ok_or_else(|| {
        WbError::InvalidUplinkLine(format!(
            "key '{}' is not in the allowed physical key list",
            spec.key
        ))
    })?;

    if spec.hold_ms > MAX_KEY_HOLD_MS {
        return Err(WbError::InvalidUplinkLine(format!(
            "hold_ms {} exceeds maximum {}ms",
            spec.hold_ms, MAX_KEY_HOLD_MS
        )));
    }
    let hold_ms = if spec.hold_ms == 0 {
        DEFAULT_KEY_HOLD_MS
    } else {
        spec.hold_ms
    };

    // Deduplicate modifiers in deterministic order (Shift, Ctrl, Alt).
    let mut modifiers = Vec::with_capacity(3);
    for candidate in [KeyModifier::Shift, KeyModifier::Ctrl, KeyModifier::Alt] {
        if spec.modifiers.contains(&candidate) {
            modifiers.push(candidate);
        }
    }

    let has_alt = modifiers.contains(&KeyModifier::Alt);
    let has_ctrl = modifiers.contains(&KeyModifier::Ctrl);
    if has_alt && matches!(key.canonical, "f4" | "tab" | "escape") {
        return Err(WbError::InvalidUplinkLine(format!(
            "dangerous OS shortcut 'alt+{}' is forbidden",
            key.canonical
        )));
    }
    if has_ctrl && key.canonical == "escape" {
        return Err(WbError::InvalidUplinkLine(
            "dangerous OS shortcut 'ctrl+escape' is forbidden".into(),
        ));
    }
    if has_ctrl && has_alt && key.canonical == "delete" {
        return Err(WbError::InvalidUplinkLine(
            "dangerous OS shortcut 'ctrl+alt+delete' is forbidden".into(),
        ));
    }

    Ok(ValidatedKeyPress {
        key,
        modifiers,
        hold_ms,
    })
}
