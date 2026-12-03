//! LZ-WB v1 byte-oriented LZSS compressor & decompressor matching `docs/PROTOCOL.md` §3 and `LZ.lua`.

use std::collections::HashMap;
use wb_types::{WbError, WbResult};

use crate::minipack::{decode_uvarint, encode_uvarint};

pub const MAX_WINDOW: usize = 4096;
pub const MIN_MATCH: usize = 3;
pub const MAX_MATCH: usize = 18;
pub const MAX_DECOMPRESS_BYTES: usize = 16 * 1024 * 1024;

pub fn compress(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() / 2 + 16);
    encode_uvarint(raw.len() as u64, &mut out);
    if raw.is_empty() {
        return out;
    }

    let mut head: HashMap<u32, usize> = HashMap::new();
    let mut pos = 0usize;

    while pos < raw.len() {
        let ctrl_idx = out.len();
        out.push(0);
        let mut ctrl = 0u8;

        for bit in 0..8 {
            if pos >= raw.len() {
                break;
            }
            let mut best_len = 0usize;
            let mut best_dist = 0usize;

            if pos + MIN_MATCH <= raw.len() {
                let h = (u32::from(raw[pos]) << 16)
                    | (u32::from(raw[pos + 1]) << 8)
                    | u32::from(raw[pos + 2]);
                if let Some(&cand) = head.get(&h) {
                    let dist = pos - cand;
                    if (1..=MAX_WINDOW).contains(&dist) {
                        let max_l = (raw.len() - pos).min(MAX_MATCH);
                        let mut m = 0usize;
                        while m < max_l && raw[cand + m] == raw[pos + m] {
                            m += 1;
                        }
                        if m >= MIN_MATCH {
                            best_len = m;
                            best_dist = dist;
                        }
                    }
                }
                head.insert(h, pos);
            }

            if best_len >= MIN_MATCH {
                ctrl |= 1 << bit;
                let token: u16 = (((best_dist - 1) as u16) << 4) | ((best_len - MIN_MATCH) as u16);
                out.extend_from_slice(&token.to_be_bytes());
                let stop = (pos + best_len).min(raw.len().saturating_sub(2));
                for k in (pos + 1)..stop {
                    let hk = (u32::from(raw[k]) << 16)
                        | (u32::from(raw[k + 1]) << 8)
                        | u32::from(raw[k + 2]);
                    head.insert(hk, k);
                }
                pos += best_len;
            } else {
                out.push(raw[pos]);
                pos += 1;
            }
        }
        out[ctrl_idx] = ctrl;
    }

    out
}

pub fn decompress(comp: &[u8]) -> WbResult<Vec<u8>> {
    let mut pos = 0usize;
    let target_len = decode_uvarint(comp, &mut pos)? as usize;
    if target_len > MAX_DECOMPRESS_BYTES {
        return Err(WbError::Protocol("LZ uncompressed_len exceeds 16MiB limit".into()));
    }
    let mut out = Vec::with_capacity(target_len);
    if target_len == 0 {
        return Ok(out);
    }

    while out.len() < target_len {
        if pos >= comp.len() {
            return Err(WbError::Protocol("LZ unexpected EOF reading ctrl".into()));
        }
        let mut ctrl = comp[pos];
        pos += 1;

        for _ in 0..8 {
            if out.len() >= target_len {
                break;
            }
            let is_match = (ctrl & 1) != 0;
            ctrl >>= 1;
            if !is_match {
                if pos >= comp.len() {
                    return Err(WbError::Protocol("LZ unexpected EOF reading literal".into()));
                }
                out.push(comp[pos]);
                pos += 1;
            } else {
                if pos + 2 > comp.len() {
                    return Err(WbError::Protocol("LZ unexpected EOF reading match".into()));
                }
                let token = u16::from_be_bytes([comp[pos], comp[pos + 1]]);
                pos += 2;
                let dist = usize::from(token >> 4) + 1;
                let mlen = usize::from(token & 0x0F) + MIN_MATCH;
                if dist > out.len() {
                    return Err(WbError::Protocol("LZ invalid match distance".into()));
                }
                if out.len() + mlen > target_len {
                    return Err(WbError::Protocol("LZ match overflows target_len".into()));
                }
                for _ in 0..mlen {
                    let b = out[out.len() - dist];
                    out.push(b);
                }
            }
        }
    }

    Ok(out)
}
