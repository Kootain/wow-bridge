//! Multi-chunk message reassembly, event deduplication with exact `lost` tracking,
//! `pkt_block_seq` gap detection, LZ decompression, and SACK missing-chunk reporting.

use std::collections::{HashMap, HashSet, VecDeque};

use wb_types::proto::{CodecKind, PacketKind};

use crate::crc::crc32_ieee;
use crate::frame::{DecodedDataFrame, WirePacket};
use crate::lz;

/// Completed reassembled logical message from the `DATA` Lane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedMessage {
    pub ns_id: u8,
    pub kind: PacketKind,
    pub topic_id: u8,
    pub status_meta: u8,
    pub corr_id: u16,
    pub codec: CodecKind,
    pub chunk_count: u16,
    pub payload: Vec<u8>,
    /// Populated for `PacketKind::Event`: number of prior events of this `(ns_id, topic_id)` lost before `corr_id`.
    pub event_lost: u16,
}

#[derive(Debug)]
struct PendingMsg {
    ns_id: u8,
    kind: PacketKind,
    topic_id: u8,
    status_meta: u8,
    corr_id: u16,
    compressed: bool,
    is_minipack: bool,
    chunk_total: u16,
    msg_crc32: Option<u32>,
    chunks: HashMap<u16, Vec<u8>>,
    highest_seen_idx: u16,
    updated_at_sec: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct MsgKey {
    kind: u8,
    ns_id: u8,
    topic_id: u8,
    corr_id: u16,
}

pub struct DataReassembler {
    msg_timeout_sec: f64,
    event_dedup_window_sec: f64,
    completed_cache_limit: usize,
    pending: HashMap<MsgKey, PendingMsg>,
    completed_ring: VecDeque<MsgKey>,
    completed_set: HashSet<MsgKey>,

    // Event deduplication & exact loss tracking per (ns_id, topic_id)
    event_seen: HashMap<(u8, u8, u16), f64>,
    event_last_seq: HashMap<(u8, u8), u16>,

    last_block_seq: Option<u16>,
    pub blocks_accepted: u64,
    pub blocks_duplicated: u64,
    pub blocks_lost_est: u64,
    pub messages_completed: u64,
    pub messages_corrupt: u64,
    pub messages_expired: u64,
}

impl Default for DataReassembler {
    fn default() -> Self {
        Self::new(30.0, 2.0, 512)
    }
}

impl DataReassembler {
    pub fn new(msg_timeout_sec: f64, event_dedup_window_sec: f64, completed_cache_limit: usize) -> Self {
        Self {
            msg_timeout_sec,
            event_dedup_window_sec,
            completed_cache_limit,
            pending: HashMap::new(),
            completed_ring: VecDeque::new(),
            completed_set: HashSet::new(),
            event_seen: HashMap::new(),
            event_last_seq: HashMap::new(),
            last_block_seq: None,
            blocks_accepted: 0,
            blocks_duplicated: 0,
            blocks_lost_est: 0,
            messages_completed: 0,
            messages_corrupt: 0,
            messages_expired: 0,
        }
    }

    /// Feed a decoded DATA Lane frame. Returns all newly completed logical messages.
    pub fn feed_frame(&mut self, frame: DecodedDataFrame, now_sec: f64) -> Vec<CompletedMessage> {
        self.gc(now_sec);

        if let Some(prev) = self.last_block_seq {
            if frame.pkt_block_seq == prev {
                self.blocks_duplicated += 1;
                return Vec::new();
            }
            let gap = frame.pkt_block_seq.wrapping_sub(prev);
            if gap > 1 && gap < 1000 {
                self.blocks_lost_est += u64::from(gap - 1);
            }
        }
        self.last_block_seq = Some(frame.pkt_block_seq);
        self.blocks_accepted += 1;

        let mut completed = Vec::new();
        for pkt in frame.packets {
            if let Some(msg) = self.feed_packet(pkt, now_sec) {
                completed.push(msg);
            }
        }
        completed
    }

    pub fn feed_packet(&mut self, pkt: WirePacket, now_sec: f64) -> Option<CompletedMessage> {
        // Fast path for Event deduplication before reassembly
        if pkt.kind == PacketKind::Event {
            let ek = (pkt.ns_id, pkt.topic_id, pkt.corr_id);
            if let Some(&seen_at) = self.event_seen.get(&ek) {
                if now_sec - seen_at <= self.event_dedup_window_sec {
                    self.event_seen.insert(ek, now_sec); // renew while repeats arrive
                    return None;
                }
            }
        }

        let key = MsgKey {
            kind: pkt.kind as u8,
            ns_id: pkt.ns_id,
            topic_id: pkt.topic_id,
            corr_id: pkt.corr_id,
        };
        let skip_completed_dedup = pkt.kind == PacketKind::Event
            || pkt.kind == PacketKind::Ctrl
            || pkt.kind == PacketKind::CallStreamChunk
            || (pkt.kind == PacketKind::Response && pkt.status_meta == 6);
        if !skip_completed_dedup && self.completed_set.contains(&key) {
            return None;
        }

        if pkt.chunk_total == 1 {
            let payload = self.finalize_payload(pkt.payload, pkt.compressed, None)?;
            return Some(self.finish_message(
                key,
                pkt.ns_id,
                pkt.kind,
                pkt.topic_id,
                pkt.status_meta,
                pkt.corr_id,
                pkt.is_minipack,
                1,
                payload,
                now_sec,
            ));
        }

        let entry = self.pending.entry(key).or_insert_with(|| PendingMsg {
            ns_id: pkt.ns_id,
            kind: pkt.kind,
            topic_id: pkt.topic_id,
            status_meta: pkt.status_meta,
            corr_id: pkt.corr_id,
            compressed: pkt.compressed,
            is_minipack: pkt.is_minipack,
            chunk_total: pkt.chunk_total,
            msg_crc32: None,
            chunks: HashMap::new(),
            highest_seen_idx: 0,
            updated_at_sec: now_sec,
        });

        if entry.chunk_total != pkt.chunk_total {
            entry.chunk_total = pkt.chunk_total;
            entry.chunks.clear();
            entry.msg_crc32 = None;
            entry.highest_seen_idx = 0;
        }
        entry.updated_at_sec = now_sec;
        entry.highest_seen_idx = entry.highest_seen_idx.max(pkt.chunk_idx);
        if let Some(c) = pkt.msg_crc32 {
            entry.msg_crc32 = Some(c);
        }
        entry.chunks.insert(pkt.chunk_idx, pkt.payload);

        if entry.chunks.len() == usize::from(entry.chunk_total) {
            let pending = self.pending.remove(&key)?;
            let mut joined = Vec::new();
            for i in 0..pending.chunk_total {
                joined.extend_from_slice(pending.chunks.get(&i)?);
            }
            let payload = self.finalize_payload(joined, pending.compressed, pending.msg_crc32)?;
            return Some(self.finish_message(
                key,
                pending.ns_id,
                pending.kind,
                pending.topic_id,
                pending.status_meta,
                pending.corr_id,
                pending.is_minipack,
                pending.chunk_total,
                payload,
                now_sec,
            ));
        }

        None
    }

    /// Number of multi-chunk messages currently awaiting remaining chunks.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Return progress `(received, total)` for an in-flight `RESPONSE` of `call_id`.
    pub fn response_progress(&self, call_id: u16) -> Option<(u16, u16)> {
        for p in self.pending.values() {
            if p.kind == PacketKind::Response && p.corr_id == call_id {
                return Some((p.chunks.len() as u16, p.chunk_total));
            }
        }
        None
    }

    /// Return `(call_id, received_chunks, total_chunks)` for all in-flight multi-chunk `RESPONSE`s.
    pub fn all_response_progress(&self) -> Vec<(u16, u16, u16)> {
        self.pending
            .values()
            .filter(|p| p.kind == PacketKind::Response)
            .map(|p| (p.corr_id, p.chunks.len() as u16, p.chunk_total))
            .collect()
    }

    /// Reset all in-flight and dedup state (e.g. when `ControlBeacon::epoch_id` changes on `/reload`).
    pub fn reset(&mut self) {
        self.pending.clear();
        self.completed_ring.clear();
        self.completed_set.clear();
        self.event_seen.clear();
        self.event_last_seq.clear();
        self.last_block_seq = None;
    }

    /// Return missing 0-based chunk indices for an in-flight `RESPONSE` of `call_id` (for SACK `/wb9 r`).
    pub fn missing_response_chunks(&self, call_id: u16) -> Vec<u16> {
        for p in self.pending.values() {
            if p.kind == PacketKind::Response && p.corr_id == call_id {
                let mut missing = Vec::new();
                for i in 0..p.chunk_total {
                    if !p.chunks.contains_key(&i) {
                        missing.push(i);
                    }
                }
                return missing;
            }
        }
        Vec::new()
    }

    fn finalize_payload(
        &mut self,
        joined: Vec<u8>,
        compressed: bool,
        expected_crc: Option<u32>,
    ) -> Option<Vec<u8>> {
        if let Some(exp) = expected_crc {
            if crc32_ieee(&joined) != exp {
                self.messages_corrupt += 1;
                return None;
            }
        }
        if compressed {
            match lz::decompress(&joined) {
                Ok(dec) => Some(dec),
                Err(_) => {
                    self.messages_corrupt += 1;
                    None
                }
            }
        } else {
            Some(joined)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_message(
        &mut self,
        key: MsgKey,
        ns_id: u8,
        kind: PacketKind,
        topic_id: u8,
        status_meta: u8,
        corr_id: u16,
        is_minipack: bool,
        chunk_count: u16,
        payload: Vec<u8>,
        now_sec: f64,
    ) -> CompletedMessage {
        let mut event_lost = 0u16;
        if kind == PacketKind::Event {
            self.event_seen.insert((ns_id, topic_id, corr_id), now_sec);
            let stream_key = (ns_id, topic_id);
            if let Some(&last_seq) = self.event_last_seq.get(&stream_key) {
                let gap = corr_id.wrapping_sub(last_seq);
                if gap > 1 && gap <= 64 {
                    event_lost = gap - 1;
                }
            }
            self.event_last_seq.insert(stream_key, corr_id);
        } else if kind != PacketKind::CallStreamChunk
            && kind != PacketKind::Ctrl
            && !(kind == PacketKind::Response && status_meta == 6)
        {
            self.mark_completed(key);
        }
        self.messages_completed += 1;

        CompletedMessage {
            ns_id,
            kind,
            topic_id,
            status_meta,
            corr_id,
            codec: if is_minipack {
                CodecKind::MiniPack
            } else {
                CodecKind::Raw
            },
            chunk_count,
            payload,
            event_lost,
        }
    }

    fn mark_completed(&mut self, key: MsgKey) {
        if self.completed_set.insert(key) {
            self.completed_ring.push_back(key);
            if self.completed_ring.len() > self.completed_cache_limit {
                if let Some(old) = self.completed_ring.pop_front() {
                    self.completed_set.remove(&old);
                }
            }
        }
    }

    fn gc(&mut self, now_sec: f64) {
        let expired: Vec<MsgKey> = self
            .pending
            .iter()
            .filter(|(_, p)| now_sec - p.updated_at_sec > self.msg_timeout_sec)
            .map(|(k, _)| *k)
            .collect();
        for k in expired {
            self.pending.remove(&k);
            self.messages_expired += 1;
        }
        self.event_seen
            .retain(|_, &mut t| now_sec - t <= self.event_dedup_window_sec);
    }
}
