//! Binary framing for Control Beacon (`WB`), FAST Lane (`WF`), DATA Lane (`WD`), and Packets.

use wb_types::proto::{
    CodecKind, ControlBeacon, ControlFlags, LaneDescriptor, LaneType, PacketKind, Priority,
    QuantLevels,
};
use wb_types::{WbError, WbResult};

use crate::crc::{crc32_ieee, crc8_smbus};

pub const MAGIC_CONTROL: [u8; 2] = *b"WB";
pub const MAGIC_FAST: [u8; 2] = *b"WF";
pub const MAGIC_DATA: [u8; 2] = *b"WD";

pub const PROTO_VER: u8 = 1;
pub const BEACON_PAYLOAD_BYTES: usize = 48;
pub const BEACON_MAX_LANES: usize = 4;

pub const LANE_HEADER_SIZE: usize = 9;
pub const LANE_TRAILER_SIZE: usize = 4;
pub const LANE_OVERHEAD: usize = LANE_HEADER_SIZE + LANE_TRAILER_SIZE;
pub const PKT_HEADER_SIZE: usize = 12;

pub const PKT_FLAG_COMPRESSED: u8 = 0x04;
pub const PKT_FLAG_MINIPACK: u8 = 0x02;
pub const PKT_FLAG_HAS_MSG_CRC32: u8 = 0x01;

/// Encode a 48-byte fixed Control Beacon payload.
pub fn encode_control_beacon(beacon: &ControlBeacon) -> [u8; BEACON_PAYLOAD_BYTES] {
    let mut buf = [0u8; BEACON_PAYLOAD_BYTES];
    buf[0..2].copy_from_slice(&MAGIC_CONTROL);
    buf[2] = beacon.proto_ver;
    buf[3] = beacon.flags.to_byte();
    buf[4..6].copy_from_slice(&beacon.epoch_id.to_be_bytes());
    buf[6..8].copy_from_slice(&beacon.ctrl_seq.to_be_bytes());
    buf[8] = beacon.layout_gen;
    let count = beacon.lanes.len().min(BEACON_MAX_LANES);
    buf[9] = count as u8;

    for (i, lane) in beacon.lanes.iter().take(count).enumerate() {
        let base = 10 + i * 8;
        buf[base] = ((lane.lane_id & 0x0F) << 4) | (lane.lane_type as u8 & 0x0F);
        let lv_code: u8 = if lane.levels == QuantLevels::Eight { 1 } else { 0 };
        let cal_bit: u8 = if lane.local_cal8 { 2 } else { 0 };
        buf[base + 1] = (lv_code << 6) | ((lane.cell_px & 0x0F) << 2) | cal_bit;
        buf[base + 2..base + 4].copy_from_slice(&lane.offset_x_px.to_be_bytes());
        buf[base + 4..base + 6].copy_from_slice(&lane.offset_y_px.to_be_bytes());
        buf[base + 6] = lane.cols;
        buf[base + 7] = lane.rows;
    }

    let crc = crc32_ieee(&buf[0..44]);
    buf[44..48].copy_from_slice(&crc.to_be_bytes());
    buf
}

/// Decode and CRC32-validate a 48-byte Control Beacon payload.
pub fn decode_control_beacon(raw: &[u8]) -> WbResult<ControlBeacon> {
    if raw.len() < BEACON_PAYLOAD_BYTES {
        return Err(WbError::Protocol("ControlBeacon buffer too short".into()));
    }
    if raw[0..2] != MAGIC_CONTROL {
        return Err(WbError::Protocol("ControlBeacon invalid magic".into()));
    }
    let expected = crc32_ieee(&raw[0..44]);
    let actual = u32::from_be_bytes(raw[44..48].try_into().unwrap());
    if expected != actual {
        return Err(WbError::Protocol(format!(
            "ControlBeacon CRC32 mismatch: got {actual:#010x}, expected {expected:#010x}"
        )));
    }
    let proto_ver = raw[2];
    if proto_ver != PROTO_VER {
        return Err(WbError::Protocol(format!(
            "Unsupported proto_ver: {proto_ver}"
        )));
    }
    let flags = ControlFlags::from_byte(raw[3]);
    let epoch_id = u16::from_be_bytes([raw[4], raw[5]]);
    let ctrl_seq = u16::from_be_bytes([raw[6], raw[7]]);
    let layout_gen = raw[8];
    let lane_count = usize::from(raw[9]);
    if lane_count > BEACON_MAX_LANES {
        return Err(WbError::Protocol(format!("Invalid lane_count: {lane_count}")));
    }

    let mut lanes = Vec::with_capacity(lane_count);
    for i in 0..lane_count {
        let base = 10 + i * 8;
        let id_type = raw[base];
        let lane_id = (id_type >> 4) & 0x0F;
        let lane_type = LaneType::from_u8(id_type & 0x0F)
            .ok_or_else(|| WbError::Protocol("Invalid lane_type".into()))?;
        let enc = raw[base + 1];
        let levels = match (enc >> 6) & 0x03 {
            0 => QuantLevels::Four,
            1 => QuantLevels::Eight,
            v => return Err(WbError::Protocol(format!("Invalid quant level code {v}"))),
        };
        let cell_px = (enc >> 2) & 0x0F;
        if cell_px < 2 {
            return Err(WbError::Protocol(format!("Invalid cell_px {cell_px}")));
        }
        let local_cal8 = (enc & 0x02) != 0;
        let offset_x_px = i16::from_be_bytes([raw[base + 2], raw[base + 3]]);
        let offset_y_px = i16::from_be_bytes([raw[base + 4], raw[base + 5]]);
        let cols = raw[base + 6];
        let rows = raw[base + 7];
        if cols == 0 || rows == 0 {
            return Err(WbError::Protocol("Lane cols/rows cannot be zero".into()));
        }
        lanes.push(LaneDescriptor {
            lane_id,
            lane_type,
            levels,
            cell_px,
            local_cal8,
            offset_x_px,
            offset_y_px,
            cols,
            rows,
        });
    }

    Ok(ControlBeacon {
        proto_ver,
        flags,
        epoch_id,
        ctrl_seq,
        layout_gen,
        lanes,
    })
}

/// Decoded single FAST State TLV entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFastSlot {
    pub ns_id: u8,
    pub slot_id: u8,
    pub codec: CodecKind,
    pub data: Vec<u8>,
}

/// Decoded FAST Lane frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedFastFrame {
    pub layout_gen: u8,
    pub fast_seq: u16,
    pub slots: Vec<RawFastSlot>,
}

pub fn encode_fast_frame(layout_gen: u8, fast_seq: u16, slots: &[RawFastSlot]) -> Vec<u8> {
    let mut payload = Vec::new();
    for s in slots {
        debug_assert!(
            s.data.len() <= u16::MAX as usize,
            "FAST slot payload exceeds u16::MAX"
        );
        let len = s.data.len().min(u16::MAX as usize);
        payload.push(s.ns_id);
        payload.push(s.slot_id);
        payload.push(match s.codec {
            CodecKind::Raw => 0,
            CodecKind::MiniPack => 1,
        });
        payload.extend_from_slice(&(len as u16).to_be_bytes());
        payload.extend_from_slice(&s.data[..len]);
    }
    let mut out = Vec::with_capacity(LANE_OVERHEAD + payload.len());
    out.extend_from_slice(&MAGIC_FAST);
    out.push(layout_gen);
    out.push(0);
    out.extend_from_slice(&fast_seq.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    let hdr_crc8 = crc8_smbus(&out[0..8]);
    out.push(hdr_crc8);
    out.extend_from_slice(&payload);
    let crc32 = crc32_ieee(&out);
    out.extend_from_slice(&crc32.to_be_bytes());
    out
}

pub fn decode_fast_frame(raw: &[u8]) -> WbResult<DecodedFastFrame> {
    if raw.len() < LANE_OVERHEAD {
        return Err(WbError::Protocol("FastFrame too short".into()));
    }
    if raw[0..2] != MAGIC_FAST {
        return Err(WbError::Protocol("FastFrame invalid magic".into()));
    }
    if crc8_smbus(&raw[0..8]) != raw[8] {
        return Err(WbError::Protocol("FastFrame header CRC8 mismatch".into()));
    }
    let layout_gen = raw[2];
    let fast_seq = u16::from_be_bytes([raw[4], raw[5]]);
    let payload_len = usize::from(u16::from_be_bytes([raw[6], raw[7]]));
    let end_payload = LANE_HEADER_SIZE + payload_len;
    if end_payload + LANE_TRAILER_SIZE > raw.len() {
        return Err(WbError::Protocol("FastFrame payload_len exceeds buffer".into()));
    }
    let expected = crc32_ieee(&raw[0..end_payload]);
    let actual = u32::from_be_bytes(raw[end_payload..end_payload + 4].try_into().unwrap());
    if expected != actual {
        return Err(WbError::Protocol("FastFrame CRC32 mismatch".into()));
    }

    let mut pos = LANE_HEADER_SIZE;
    let mut slots = Vec::new();
    while pos < end_payload {
        if pos + 5 > end_payload {
            return Err(WbError::Protocol("FastFrame truncated TLV header".into()));
        }
        let ns_id = raw[pos];
        let slot_id = raw[pos + 1];
        let codec = match raw[pos + 2] {
            0 => CodecKind::Raw,
            1 => CodecKind::MiniPack,
            v => return Err(WbError::Protocol(format!("FastFrame unknown codec {v}"))),
        };
        let len = usize::from(u16::from_be_bytes([raw[pos + 3], raw[pos + 4]]));
        pos += 5;
        if pos + len > end_payload {
            return Err(WbError::Protocol("FastFrame truncated TLV payload".into()));
        }
        slots.push(RawFastSlot {
            ns_id,
            slot_id,
            codec,
            data: raw[pos..pos + len].to_vec(),
        });
        pos += len;
    }

    Ok(DecodedFastFrame {
        layout_gen,
        fast_seq,
        slots,
    })
}

/// Decoded single Packet inside a DATA Lane frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WirePacket {
    pub ns_id: u8,
    pub kind: PacketKind,
    pub priority: Priority,
    pub compressed: bool,
    pub is_minipack: bool,
    pub topic_id: u8,
    pub status_meta: u8,
    pub corr_id: u16,
    pub chunk_idx: u16,
    pub chunk_total: u16,
    pub payload: Vec<u8>,
    pub msg_crc32: Option<u32>,
}

pub fn encode_packet(pkt: &WirePacket) -> Vec<u8> {
    let mut flags = 0u8;
    if pkt.compressed {
        flags |= PKT_FLAG_COMPRESSED;
    }
    if pkt.is_minipack {
        flags |= PKT_FLAG_MINIPACK;
    }
    if pkt.msg_crc32.is_some() {
        flags |= PKT_FLAG_HAS_MSG_CRC32;
    }
    let kpf = ((pkt.kind as u8) << 5) | ((pkt.priority as u8) << 3) | (flags & 0x07);
    let mut out = Vec::with_capacity(
        PKT_HEADER_SIZE + pkt.payload.len() + if pkt.msg_crc32.is_some() { 4 } else { 0 },
    );
    out.push(pkt.ns_id);
    out.push(kpf);
    out.push(pkt.topic_id);
    out.push(pkt.status_meta);
    out.extend_from_slice(&pkt.corr_id.to_be_bytes());
    out.extend_from_slice(&pkt.chunk_idx.to_be_bytes());
    out.extend_from_slice(&pkt.chunk_total.to_be_bytes());
    out.extend_from_slice(&(pkt.payload.len() as u16).to_be_bytes());
    out.extend_from_slice(&pkt.payload);
    if let Some(crc) = pkt.msg_crc32 {
        out.extend_from_slice(&crc.to_be_bytes());
    }
    out
}

/// Decoded DATA Lane frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedDataFrame {
    pub layout_gen: u8,
    pub pkt_block_seq: u16,
    pub packets: Vec<WirePacket>,
}

pub fn encode_data_frame(layout_gen: u8, pkt_block_seq: u16, packets: &[WirePacket]) -> Vec<u8> {
    let mut packed = Vec::new();
    for p in packets {
        packed.extend_from_slice(&encode_packet(p));
    }
    let mut out = Vec::with_capacity(LANE_OVERHEAD + packed.len());
    out.extend_from_slice(&MAGIC_DATA);
    out.push(layout_gen);
    out.push(0);
    out.extend_from_slice(&pkt_block_seq.to_be_bytes());
    out.extend_from_slice(&(packed.len() as u16).to_be_bytes());
    let hdr_crc8 = crc8_smbus(&out[0..8]);
    out.push(hdr_crc8);
    out.extend_from_slice(&packed);
    let crc32 = crc32_ieee(&out);
    out.extend_from_slice(&crc32.to_be_bytes());
    out
}

pub fn decode_data_frame(raw: &[u8]) -> WbResult<DecodedDataFrame> {
    if raw.len() < LANE_OVERHEAD {
        return Err(WbError::Protocol("DataFrame too short".into()));
    }
    if raw[0..2] != MAGIC_DATA {
        return Err(WbError::Protocol("DataFrame invalid magic".into()));
    }
    if crc8_smbus(&raw[0..8]) != raw[8] {
        return Err(WbError::Protocol("DataFrame header CRC8 mismatch".into()));
    }
    let layout_gen = raw[2];
    let pkt_block_seq = u16::from_be_bytes([raw[4], raw[5]]);
    let pkt_len = usize::from(u16::from_be_bytes([raw[6], raw[7]]));
    let end_payload = LANE_HEADER_SIZE + pkt_len;
    if end_payload + LANE_TRAILER_SIZE > raw.len() {
        return Err(WbError::Protocol("DataFrame pkt_len exceeds buffer".into()));
    }
    let expected = crc32_ieee(&raw[0..end_payload]);
    let actual = u32::from_be_bytes(raw[end_payload..end_payload + 4].try_into().unwrap());
    if expected != actual {
        return Err(WbError::Protocol("DataFrame CRC32 mismatch".into()));
    }

    let mut pos = LANE_HEADER_SIZE;
    let mut packets = Vec::new();
    while pos < end_payload {
        if pos + PKT_HEADER_SIZE > end_payload {
            return Err(WbError::Protocol("DataFrame truncated packet header".into()));
        }
        let ns_id = raw[pos];
        let kpf = raw[pos + 1];
        let kind = PacketKind::from_u8((kpf >> 5) & 0x07)
            .ok_or_else(|| WbError::Protocol("Invalid packet kind".into()))?;
        let priority = Priority::from_u8((kpf >> 3) & 0x03).unwrap();
        let flags = kpf & 0x07;
        let compressed = (flags & PKT_FLAG_COMPRESSED) != 0;
        let is_minipack = (flags & PKT_FLAG_MINIPACK) != 0;
        let has_msg_crc = (flags & PKT_FLAG_HAS_MSG_CRC32) != 0;

        let topic_id = raw[pos + 2];
        let status_meta = raw[pos + 3];
        let corr_id = u16::from_be_bytes([raw[pos + 4], raw[pos + 5]]);
        let chunk_idx = u16::from_be_bytes([raw[pos + 6], raw[pos + 7]]);
        let chunk_total = u16::from_be_bytes([raw[pos + 8], raw[pos + 9]]);
        let plen = usize::from(u16::from_be_bytes([raw[pos + 10], raw[pos + 11]]));
        if chunk_total == 0 || chunk_idx >= chunk_total {
            return Err(WbError::Protocol(format!(
                "Invalid chunk indices {chunk_idx}/{chunk_total}"
            )));
        }
        pos += PKT_HEADER_SIZE;
        let need = plen + if has_msg_crc { 4 } else { 0 };
        if pos + need > end_payload {
            return Err(WbError::Protocol("DataFrame truncated packet payload".into()));
        }
        let payload = raw[pos..pos + plen].to_vec();
        pos += plen;
        let msg_crc32 = if has_msg_crc {
            let c = u32::from_be_bytes(raw[pos..pos + 4].try_into().unwrap());
            pos += 4;
            Some(c)
        } else {
            None
        };
        packets.push(WirePacket {
            ns_id,
            kind,
            priority,
            compressed,
            is_minipack,
            topic_id,
            status_meta,
            corr_id,
            chunk_idx,
            chunk_total,
            payload,
            msg_crc32,
        });
    }

    Ok(DecodedDataFrame {
        layout_gen,
        pkt_block_seq,
        packets,
    })
}
