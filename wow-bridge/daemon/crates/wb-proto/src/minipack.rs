//! MiniPack v1 codec & unpadded RFC 4648 Base64Url matching `docs/PROTOCOL.md` §1.4, §1.5, §2.

use wb_types::{WbError, WbResult};

pub const TAG_NULL: u8 = 0x00;
pub const TAG_FALSE: u8 = 0x01;
pub const TAG_TRUE: u8 = 0x02;
pub const TAG_UINT: u8 = 0x03;
pub const TAG_NEGINT: u8 = 0x04;
pub const TAG_FLOAT64: u8 = 0x05;
pub const TAG_STR: u8 = 0x06;
pub const TAG_BYTES: u8 = 0x07;
pub const TAG_ARRAY: u8 = 0x08;
pub const TAG_MAP: u8 = 0x09;

pub const MAX_SAFE_INT: u64 = 9_007_199_254_740_991; // 2^53 - 1

#[derive(Debug, Clone, PartialEq)]
pub enum MpValue {
    Null,
    Bool(bool),
    UInt(u64),
    NegInt(u64), // magnitude > 0 representing -(mag)
    Float64(f64),
    Str(String),
    Bytes(Vec<u8>),
    Array(Vec<MpValue>),
    Map(Vec<(MpValue, MpValue)>),
}

impl MpValue {
    pub fn int(v: i64) -> Self {
        if v >= 0 {
            Self::UInt(v as u64)
        } else {
            Self::NegInt(v.unsigned_abs())
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::UInt(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn map_get(&self, key: &str) -> Option<&MpValue> {
        if let Self::Map(pairs) = self {
            for (k, v) in pairs {
                if k.as_str() == Some(key) {
                    return Some(v);
                }
            }
        }
        None
    }
}

pub fn encode_uvarint(mut n: u64, out: &mut Vec<u8>) {
    while n >= 128 {
        out.push(((n & 0x7F) as u8) | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

pub fn decode_uvarint(data: &[u8], pos: &mut usize) -> WbResult<u64> {
    let mut res: u64 = 0;
    let mut shift: u32 = 0;
    for _ in 0..9 {
        if *pos >= data.len() {
            return Err(WbError::Protocol("truncated uvarint".into()));
        }
        let b = data[*pos];
        *pos += 1;
        res |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Ok(res);
        }
        shift += 7;
    }
    Err(WbError::Protocol("uvarint overflow".into()))
}

pub fn encode(val: &MpValue, deterministic: bool) -> Vec<u8> {
    let mut out = Vec::new();
    encode_into(val, &mut out, deterministic);
    out
}

fn encode_into(val: &MpValue, out: &mut Vec<u8>, deterministic: bool) {
    match val {
        MpValue::Null => out.push(TAG_NULL),
        MpValue::Bool(false) => out.push(TAG_FALSE),
        MpValue::Bool(true) => out.push(TAG_TRUE),
        MpValue::UInt(n) => {
            out.push(TAG_UINT);
            encode_uvarint(*n, out);
        }
        MpValue::NegInt(mag) => {
            out.push(TAG_NEGINT);
            encode_uvarint(*mag, out);
        }
        MpValue::Float64(f) => {
            out.push(TAG_FLOAT64);
            out.extend_from_slice(&f.to_be_bytes());
        }
        MpValue::Str(s) => {
            out.push(TAG_STR);
            encode_uvarint(s.len() as u64, out);
            out.extend_from_slice(s.as_bytes());
        }
        MpValue::Bytes(b) => {
            out.push(TAG_BYTES);
            encode_uvarint(b.len() as u64, out);
            out.extend_from_slice(b);
        }
        MpValue::Array(items) => {
            out.push(TAG_ARRAY);
            encode_uvarint(items.len() as u64, out);
            for item in items {
                encode_into(item, out, deterministic);
            }
        }
        MpValue::Map(pairs) => {
            out.push(TAG_MAP);
            encode_uvarint(pairs.len() as u64, out);
            if deterministic && pairs.len() > 1 {
                let mut encoded_pairs: Vec<(Vec<u8>, &MpValue)> = pairs
                    .iter()
                    .map(|(k, v)| (encode(k, true), v))
                    .collect();
                encoded_pairs.sort_by(|a, b| a.0.cmp(&b.0));
                for (kb, v) in encoded_pairs {
                    out.extend_from_slice(&kb);
                    encode_into(v, out, deterministic);
                }
            } else {
                for (k, v) in pairs {
                    encode_into(k, out, deterministic);
                    encode_into(v, out, deterministic);
                }
            }
        }
    }
}

pub fn decode(data: &[u8]) -> WbResult<MpValue> {
    let mut pos = 0usize;
    let val = decode_at(data, &mut pos, 0)?;
    Ok(val)
}

fn decode_at(data: &[u8], pos: &mut usize, depth: usize) -> WbResult<MpValue> {
    if depth > 64 {
        return Err(WbError::Protocol("MiniPack max nesting depth exceeded".into()));
    }
    if *pos >= data.len() {
        return Err(WbError::Protocol("MiniPack unexpected EOF".into()));
    }
    let tag = data[*pos];
    *pos += 1;
    match tag {
        TAG_NULL => Ok(MpValue::Null),
        TAG_FALSE => Ok(MpValue::Bool(false)),
        TAG_TRUE => Ok(MpValue::Bool(true)),
        TAG_UINT => Ok(MpValue::UInt(decode_uvarint(data, pos)?)),
        TAG_NEGINT => Ok(MpValue::NegInt(decode_uvarint(data, pos)?)),
        TAG_FLOAT64 => {
            if *pos + 8 > data.len() {
                return Err(WbError::Protocol("MiniPack truncated float64".into()));
            }
            let bytes: [u8; 8] = data[*pos..*pos + 8].try_into().unwrap();
            *pos += 8;
            Ok(MpValue::Float64(f64::from_be_bytes(bytes)))
        }
        TAG_STR => {
            let n = decode_uvarint(data, pos)? as usize;
            if *pos + n > data.len() {
                return Err(WbError::Protocol("MiniPack truncated string".into()));
            }
            let s = String::from_utf8_lossy(&data[*pos..*pos + n]).into_owned();
            *pos += n;
            Ok(MpValue::Str(s))
        }
        TAG_BYTES => {
            let n = decode_uvarint(data, pos)? as usize;
            if *pos + n > data.len() {
                return Err(WbError::Protocol("MiniPack truncated bytes".into()));
            }
            let b = data[*pos..*pos + n].to_vec();
            *pos += n;
            Ok(MpValue::Bytes(b))
        }
        TAG_ARRAY => {
            let n = decode_uvarint(data, pos)? as usize;
            if n > 1_000_000 {
                return Err(WbError::Protocol("MiniPack array too large".into()));
            }
            let mut items = Vec::with_capacity(n.min(1024));
            for _ in 0..n {
                items.push(decode_at(data, pos, depth + 1)?);
            }
            Ok(MpValue::Array(items))
        }
        TAG_MAP => {
            let n = decode_uvarint(data, pos)? as usize;
            if n > 1_000_000 {
                return Err(WbError::Protocol("MiniPack map too large".into()));
            }
            let mut pairs = Vec::with_capacity(n.min(1024));
            for _ in 0..n {
                let k = decode_at(data, pos, depth + 1)?;
                let v = decode_at(data, pos, depth + 1)?;
                pairs.push((k, v));
            }
            Ok(MpValue::Map(pairs))
        }
        _ => Err(WbError::Protocol(format!("MiniPack unknown tag: {tag:#04x}"))),
    }
}

const B64_ENC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub fn base64url_encode(raw: &[u8]) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity((raw.len() * 4).div_ceil(3));
    let mut i = 0;
    while i < raw.len() {
        let b0 = raw[i];
        let b1 = raw.get(i + 1).copied();
        let b2 = raw.get(i + 2).copied();
        out.push(B64_ENC[(b0 >> 2) as usize] as char);
        out.push(B64_ENC[(((b0 & 0x03) << 4) | (b1.unwrap_or(0) >> 4)) as usize] as char);
        if let Some(v1) = b1 {
            out.push(B64_ENC[(((v1 & 0x0F) << 2) | (b2.unwrap_or(0) >> 6)) as usize] as char);
            if let Some(v2) = b2 {
                out.push(B64_ENC[(v2 & 0x3F) as usize] as char);
            }
        }
        i += 3;
    }
    out
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

pub fn base64url_decode(s: &str) -> WbResult<Vec<u8>> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if bytes.len() % 4 == 1 {
        return Err(WbError::Protocol("invalid base64url length".into()));
    }
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let mut i = 0;
    while i < bytes.len() {
        let c0 = b64_val(bytes[i]).ok_or_else(|| WbError::Protocol("bad base64url char".into()))?;
        let c1 = b64_val(bytes[i + 1]).ok_or_else(|| WbError::Protocol("bad base64url char".into()))?;
        out.push((c0 << 2) | (c1 >> 4));
        if i + 2 < bytes.len() {
            let c2 = b64_val(bytes[i + 2]).ok_or_else(|| WbError::Protocol("bad base64url char".into()))?;
            out.push(((c1 & 0x0F) << 4) | (c2 >> 2));
            if i + 3 < bytes.len() {
                let c3 = b64_val(bytes[i + 3]).ok_or_else(|| WbError::Protocol("bad base64url char".into()))?;
                out.push(((c2 & 0x03) << 6) | c3);
            }
        }
        i += 4;
    }
    Ok(out)
}
