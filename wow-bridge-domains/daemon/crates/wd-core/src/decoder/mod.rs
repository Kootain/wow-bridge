//! Lua MiniPack Plan A+B, legacy Map, and Glyph table decoders for all game domains.

pub mod auction;
pub mod combat;
pub mod core;
pub mod inventory;
pub mod social;
pub mod world;

use serde_json::{Map, Number, Value};
use wb_proto::minipack::MpValue;

/// Parse WoW compact or compound duration text (e.g. `"27 m"`, `"1m 14s"`, `"8.5s"`, `"1h 5m"`, `"<1m"`, `"12"`) into seconds.
pub fn parse_duration_text(text: Option<&str>) -> Option<f64> {
    let raw = text?.trim();
    if raw.is_empty() {
        return None;
    }
    let s = raw.strip_prefix('<').unwrap_or(raw).trim();
    if s.is_empty() {
        return None;
    }

    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut total = 0.0f64;
    let mut parts = 0usize;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let num_start = i;
        let mut saw_digit = false;
        let mut saw_dot = false;
        while i < bytes.len() {
            let b = bytes[i];
            if b.is_ascii_digit() {
                saw_digit = true;
                i += 1;
            } else if b == b'.' && !saw_dot {
                saw_dot = true;
                i += 1;
            } else {
                break;
            }
        }
        if !saw_digit {
            return None;
        }
        let val: f64 = s[num_start..i].parse().ok()?;
        if !val.is_finite() || val < 0.0 {
            return None;
        }

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let unit = s[unit_start..i].to_ascii_lowercase();
        let mult = match unit.as_str() {
            "" | "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            "d" => 86_400.0,
            _ => return None,
        };
        total += val * mult;
        parts += 1;
    }

    if parts > 0 && total.is_finite() {
        Some(total)
    } else {
        None
    }
}

/// Parse a Glyph-decoded integer string (ignoring commas and whitespace), or return `None`.
pub fn parse_int_or_none(text: Option<&str>) -> Option<i64> {
    let raw = text?.trim();
    if raw.is_empty() {
        return None;
    }
    let cleaned: String = raw.chars().filter(|&c| c != ',').collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return None;
    }
    if let Ok(v) = cleaned.parse::<i64>() {
        return Some(v);
    }
    if let Ok(f) = cleaned.parse::<f64>() {
        if f.is_finite() {
            return Some(f as i64);
        }
    }
    None
}

/// Extract an `i64` from any numeric/bool/string `MpValue`.
pub fn mp_to_i64(v: &MpValue) -> Option<i64> {
    match v {
        MpValue::UInt(n) => i64::try_from(*n).ok(),
        MpValue::NegInt(mag) => i128::from(*mag)
            .checked_neg()
            .and_then(|n| i64::try_from(n).ok()),
        MpValue::Float64(f) if f.is_finite() => Some(*f as i64),
        MpValue::Bool(b) => Some(if *b { 1 } else { 0 }),
        MpValue::Str(s) => parse_int_or_none(Some(s)),
        _ => None,
    }
}

/// Extract an `u32` from `MpValue`.
pub fn mp_to_u32(v: &MpValue) -> Option<u32> {
    mp_to_i64(v).and_then(|n| u32::try_from(n).ok())
}

/// Extract an `f64` from `MpValue`.
pub fn mp_to_f64(v: &MpValue) -> Option<f64> {
    match v {
        MpValue::Float64(f) if f.is_finite() => Some(*f),
        MpValue::UInt(n) => Some(*n as f64),
        MpValue::NegInt(mag) => Some(-(*mag as f64)),
        MpValue::Str(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

/// Extract a `bool` from `MpValue` matching Lua/Python truthiness.
pub fn mp_to_bool(v: &MpValue) -> Option<bool> {
    match v {
        MpValue::Bool(b) => Some(*b),
        MpValue::UInt(n) => Some(*n != 0),
        MpValue::NegInt(_) => Some(true),
        MpValue::Float64(f) => Some(*f != 0.0),
        MpValue::Null => Some(false),
        _ => None,
    }
}

/// Extract a string representation from `MpValue` (returning `None` for `Null` / containers).
pub fn mp_to_string(v: &MpValue) -> Option<String> {
    match v {
        MpValue::Str(s) => Some(s.clone()),
        MpValue::UInt(n) => Some(n.to_string()),
        MpValue::NegInt(mag) => Some(format!("-{mag}")),
        MpValue::Float64(f) if f.is_finite() => Some(f.to_string()),
        MpValue::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Normalize a Lua MiniPack array or empty table (`{}` decoded as empty Map or Array)
/// into a `Vec<String>`.
pub fn as_str_list(v: &MpValue) -> Option<Vec<String>> {
    match v {
        MpValue::Array(items) => Some(items.iter().filter_map(mp_to_string).collect()),
        MpValue::Map(pairs) => {
            if pairs.is_empty() {
                return Some(Vec::new());
            }
            let mut indexed: Vec<(i64, String)> = Vec::with_capacity(pairs.len());
            for (k, val) in pairs {
                let idx = mp_to_i64(k)?;
                let s = mp_to_string(val)?;
                indexed.push((idx, s));
            }
            indexed.sort_by_key(|(idx, _)| *idx);
            Some(indexed.into_iter().map(|(_, s)| s).collect())
        }
        _ => None,
    }
}

/// Expand either a flat list `["combat.vitals"]` or grouped map `{"combat": ["vitals"]}`
/// into sorted `"domain.capability"` strings. Handles empty Lua `{}` cleanly.
pub fn expand_grouped_caps(v: &MpValue) -> Option<Vec<String>> {
    match v {
        MpValue::Array(items) => Some(items.iter().filter_map(mp_to_string).collect()),
        MpValue::Map(pairs) => {
            if pairs.is_empty() {
                return Some(Vec::new());
            }
            if pairs.iter().all(|(k, _)| matches!(k, MpValue::UInt(_) | MpValue::NegInt(_))) {
                return as_str_list(v);
            }
            let mut out = Vec::new();
            for (dom_k, caps_v) in pairs {
                let Some(dom) = mp_to_string(dom_k) else {
                    continue;
                };
                if let Some(caps) = as_str_list(caps_v) {
                    for c in caps {
                        out.push(format!("{dom}.{c}"));
                    }
                }
            }
            out.sort();
            out.dedup();
            Some(out)
        }
        _ => None,
    }
}

/// Map compact integer app state enum (`0..=5`) or string state to canonical state name.
pub fn decode_app_state(v: &MpValue) -> String {
    match v {
        MpValue::UInt(0) => "STOPPED".to_string(),
        MpValue::UInt(1) => "RUNNING".to_string(),
        MpValue::UInt(2) => "PENDING_START".to_string(),
        MpValue::UInt(3) => "PENDING_STOP".to_string(),
        MpValue::UInt(4) => "MISSING_DEPS".to_string(),
        MpValue::UInt(5) => "ERROR".to_string(),
        MpValue::Str(s) if !s.is_empty() => s.clone(),
        _ => "STOPPED".to_string(),
    }
}

/// Convert a MiniPack `MpValue` into a `serde_json::Value` for generic IPC DTOs.
pub fn mp_to_json(v: &MpValue) -> Value {
    match v {
        MpValue::Null => Value::Null,
        MpValue::Bool(b) => Value::Bool(*b),
        MpValue::UInt(n) => Value::Number(Number::from(*n)),
        MpValue::NegInt(mag) => {
            let signed = i128::from(*mag).saturating_neg();
            if let Ok(i) = i64::try_from(signed) {
                Value::Number(Number::from(i))
            } else {
                Number::from_f64(signed as f64)
                    .map(Value::Number)
                    .unwrap_or(Value::Null)
            }
        }
        MpValue::Float64(f) => Number::from_f64(*f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        MpValue::Str(s) => Value::String(s.clone()),
        MpValue::Bytes(b) => Value::Array(b.iter().map(|&x| Value::Number(Number::from(x))).collect()),
        MpValue::Array(items) => Value::Array(items.iter().map(mp_to_json).collect()),
        MpValue::Map(pairs) => {
            let mut map = Map::with_capacity(pairs.len());
            for (k, val) in pairs {
                let key_str = mp_to_string(k).unwrap_or_else(|| format!("{k:?}"));
                map.insert(key_str, mp_to_json(val));
            }
            Value::Object(map)
        }
    }
}

/// Convert a `serde_json::Value` into a MiniPack `MpValue` for uplink `LocalQuery` / `LocalCall`.
pub fn json_to_mp(v: &Value) -> MpValue {
    match v {
        Value::Null => MpValue::Null,
        Value::Bool(b) => MpValue::Bool(*b),
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                MpValue::UInt(u)
            } else if let Some(i) = n.as_i64() {
                MpValue::int(i)
            } else if let Some(f) = n.as_f64() {
                MpValue::Float64(f)
            } else {
                MpValue::Null
            }
        }
        Value::String(s) => MpValue::Str(s.clone()),
        Value::Array(items) => MpValue::Array(items.iter().map(json_to_mp).collect()),
        Value::Object(map) => {
            let pairs = map
                .iter()
                .map(|(k, val)| (MpValue::Str(k.clone()), json_to_mp(val)))
                .collect();
            MpValue::Map(pairs)
        }
    }
}

/// Helper to look up a key from an `MpValue::Map` trying multiple alias names.
pub fn map_get_any<'a>(v: &'a MpValue, keys: &[&str]) -> Option<&'a MpValue> {
    for &k in keys {
        if let Some(hit) = v.map_get(k) {
            return Some(hit);
        }
    }
    None
}
