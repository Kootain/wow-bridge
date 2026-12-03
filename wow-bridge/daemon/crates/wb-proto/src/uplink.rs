//! `/wb9` Uplink command encoder matching `docs/PROTOCOL.md` Section 6 and `Uplink.lua`.

use wb_types::{WbError, WbResult};

use crate::crc::crc16_hex;
use crate::minipack::base64url_encode;

pub const MAX_UPLINK_LINE_BYTES: usize = 250;

pub const CALL_FLAG_HARDWARE_CLICK: u8 = 0x01;
pub const CALL_FLAG_STREAMING: u8 = 0x02;

fn wrap_wb9(body: &str) -> WbResult<String> {
    let line = format!("/wb9 {body} #{}", crc16_hex(body.as_bytes()));
    if line.len() > MAX_UPLINK_LINE_BYTES {
        return Err(WbError::InvalidUplinkLine(format!(
            "uplink line {} bytes exceeds max {}",
            line.len(),
            MAX_UPLINK_LINE_BYTES
        )));
    }
    Ok(line)
}

fn validate_ident(s: &str, label: &str) -> WbResult<()> {
    if s.is_empty()
        || s.bytes()
            .any(|b| b <= 0x20 || b >= 0x7F || b == b'|' || b == b';' || b == b':')
    {
        return Err(WbError::InvalidUplinkLine(format!(
            "invalid {label}: {s:?}"
        )));
    }
    Ok(())
}

/// Encode a single or batched read-only query line:
/// `/wb9 q <call_id> <ns>:<method> <b64url_or_~>[;...] #<crc16>`
pub fn encode_query_line(call_id: u16, items: &[(&str, &str, &[u8])]) -> WbResult<String> {
    if call_id == 0 || items.is_empty() {
        return Err(WbError::InvalidUplinkLine(
            "query requires call_id >= 1 and >= 1 item".into(),
        ));
    }
    let mut specs = Vec::with_capacity(items.len());
    for &(ns, method, payload) in items {
        validate_ident(ns, "namespace")?;
        validate_ident(method, "method")?;
        let tok = if payload.is_empty() {
            "~".to_string()
        } else {
            base64url_encode(payload)
        };
        specs.push(format!("{ns}:{method} {tok}"));
    }
    let body = format!("q {call_id} {}", specs.join(";"));
    wrap_wb9(&body)
}

/// Encode an idempotent command or streaming call into 1 `/wb9 c` line (or multiple `/wb9 m` chunks if >250B).
pub fn encode_call_lines(
    call_id: u16,
    ns: &str,
    method: &str,
    flags: u8,
    payload: &[u8],
) -> WbResult<Vec<String>> {
    if call_id == 0 {
        return Err(WbError::InvalidUplinkLine("call_id must be >= 1".into()));
    }
    validate_ident(ns, "namespace")?;
    validate_ident(method, "method")?;

    let b64 = if payload.is_empty() {
        "~".to_string()
    } else {
        base64url_encode(payload)
    };
    let single_body = format!("c {call_id} {ns}:{method} {flags:x} {b64}");
    if let Ok(line) = wrap_wb9(&single_body) {
        return Ok(vec![line]);
    }

    // Auto-split into `/wb9 m <call_id> <part>/<total> <ns>:<method> <flags> <chunk> #<crc16>`
    let overhead = format!("/wb9 m {call_id} 99/99 {ns}:{method} {flags:x}  #0000").len();
    if overhead >= MAX_UPLINK_LINE_BYTES - 16 {
        return Err(WbError::InvalidUplinkLine(
            "namespace/method too long for multipart uplink".into(),
        ));
    }
    let chunk_max = MAX_UPLINK_LINE_BYTES - overhead;
    let total = b64.len().div_ceil(chunk_max);
    if total > 99 {
        return Err(WbError::InvalidUplinkLine(
            "uplink payload exceeds 99 chunks".into(),
        ));
    }
    let mut lines = Vec::with_capacity(total);
    for idx in 0..total {
        let start = idx * chunk_max;
        let end = (start + chunk_max).min(b64.len());
        let body = format!("m {call_id} {idx}/{total} {ns}:{method} {flags:x} {}", &b64[start..end]);
        lines.push(wrap_wb9(&body)?);
    }
    Ok(lines)
}

/// Compact sorted chunk indices into range notation (e.g. `[1,2,3,7,9,10]` -> `"1-3,7,9-10"`).
pub fn format_sack_ranges(indices: &[u16]) -> String {
    if indices.is_empty() {
        return String::new();
    }
    let mut sorted = indices.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut parts = Vec::new();
    let mut start = sorted[0];
    let mut prev = sorted[0];
    for &idx in &sorted[1..] {
        if idx == prev + 1 {
            prev = idx;
        } else {
            if start == prev {
                parts.push(start.to_string());
            } else {
                parts.push(format!("{start}-{prev}"));
            }
            start = idx;
            prev = idx;
        }
    }
    if start == prev {
        parts.push(start.to_string());
    } else {
        parts.push(format!("{start}-{prev}"));
    }
    parts.join(",")
}

/// Encode SACK selective retransmit command(s): `/wb9 r <call_id> <ranges> #<crc16>`.
pub fn encode_sack_lines(call_id: u16, missing_indices: &[u16]) -> WbResult<Vec<String>> {
    if missing_indices.is_empty() {
        return Ok(Vec::new());
    }
    let ranges = format_sack_ranges(missing_indices);
    let body = format!("r {call_id} {ranges}");
    if let Ok(line) = wrap_wb9(&body) {
        return Ok(vec![line]);
    }
    // Split range tokens across multiple `/wb9 r` lines if needed
    let mut lines = Vec::new();
    let mut cur = String::new();
    for tok in ranges.split(',') {
        let cand = if cur.is_empty() {
            format!("r {call_id} {tok}")
        } else {
            format!("r {call_id} {cur},{tok}")
        };
        if wrap_wb9(&cand).is_ok() {
            if !cur.is_empty() {
                cur.push(',');
            }
            cur.push_str(tok);
        } else {
            if !cur.is_empty() {
                lines.push(wrap_wb9(&format!("r {call_id} {cur}"))?);
            }
            cur = tok.to_string();
        }
    }
    if !cur.is_empty() {
        lines.push(wrap_wb9(&format!("r {call_id} {cur}"))?);
    }
    Ok(lines)
}

/// Encode Manifest sync command: `/wb9 sync <seq> #<crc16>`.
pub fn encode_sync_line(seq: u16) -> WbResult<String> {
    wrap_wb9(&format!("sync {seq}"))
}
