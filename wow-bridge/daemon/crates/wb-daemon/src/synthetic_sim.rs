use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use wb_capture::{OpticalDistortion, SyntheticCapture};
use wb_input::MockInjector;
use wb_proto::crc::{crc16_hex, crc32_ieee};
use wb_proto::frame::{encode_data_frame, encode_fast_frame, RawFastSlot, WirePacket};
use wb_proto::lz;
use wb_proto::minipack::{self, base64url_decode, MpValue};
use wb_proto::optical::{render_beacon_image, render_lane_image};
use wb_types::capture::{CaptureBackend, Region, RgbImage, WindowInfo};
use wb_types::input::{ClickTarget, KeyPressSpec, UplinkInjector};
use wb_types::proto::{
    CodecKind, ControlBeacon, ControlFlags, LaneDescriptor, LaneType, ManifestApp,
    ManifestSnapshot, ManifestTopic, PacketKind, Priority, QuantLevels, ResponseStatus, StreamMode,
};
use wb_types::WbResult;

use crate::manifest::encode_manifest_minipack;

const SIM_NS: &str = "demo";
const SIM_NS_ID: u8 = 1;
const QUERY_BAG_FREE_ID: u8 = 1;
const QUERY_PING_ID: u8 = 2;
const QUERY_LARGE_ID: u8 = 3;
const CALL_TRADE_ACCEPT_ID: u8 = 1;
const CALL_AH_SCAN_ID: u8 = 2;

const BEACON_X: u32 = 20;
const BEACON_Y: u32 = 16;
const BEACON_CELL_PX: u32 = 4;

struct PendingClickSim {
    call_id: u16,
}

struct MultipartBuffer {
    total: usize,
    parts: HashMap<usize, String>,
    ns: String,
    method: String,
    flags: u8,
}

struct SyntheticWorld {
    capture: SyntheticCapture,
    distortion: OpticalDistortion,
    epoch_id: u16,
    ctrl_seq: u16,
    fast_seq: u16,
    pkt_block_seq: u16,
    event_seq: u16,
    stream_seq: u16,
    tick_count: u64,
    drop_chunk_once: bool,

    fast_lane: LaneDescriptor,
    data_lane: LaneDescriptor,
    aux_lane: LaneDescriptor,

    data_queue: VecDeque<WirePacket>,
    sack_cache: HashMap<u16, Vec<WirePacket>>,
    pending_click: Option<PendingClickSim>,
    multipart: HashMap<u16, MultipartBuffer>,
}

impl SyntheticWorld {
    fn new(drop_chunk_once: bool) -> Self {
        let fast_lane = LaneDescriptor {
            lane_id: 0,
            lane_type: LaneType::Fast,
            levels: QuantLevels::Four,
            cell_px: 4,
            local_cal8: false,
            offset_x_px: 0,
            offset_y_px: 20,
            cols: 24,
            rows: 4,
        };
        let data_lane = LaneDescriptor {
            lane_id: 1,
            lane_type: LaneType::Data,
            levels: QuantLevels::Eight,
            cell_px: 4,
            local_cal8: true,
            offset_x_px: 104,
            offset_y_px: 0,
            cols: 40,
            rows: 12,
        };
        let aux_lane = LaneDescriptor {
            lane_id: 2,
            lane_type: LaneType::AuxRoi,
            levels: QuantLevels::Four,
            cell_px: 2,
            local_cal8: false,
            offset_x_px: 0,
            offset_y_px: 44,
            cols: 8,
            rows: 4,
        };

        let mut world = Self {
            capture: SyntheticCapture::new(640, 360),
            distortion: OpticalDistortion::display_p3_preset(),
            epoch_id: 1,
            ctrl_seq: 0,
            fast_seq: 0,
            pkt_block_seq: 0,
            event_seq: 0,
            stream_seq: 0,
            tick_count: 0,
            drop_chunk_once,
            fast_lane,
            data_lane,
            aux_lane,
            data_queue: VecDeque::new(),
            sack_cache: HashMap::new(),
            pending_click: None,
            multipart: HashMap::new(),
        };
        world.enqueue_manifest();
        world
    }

    fn manifest_snapshot(&self) -> ManifestSnapshot {
        ManifestSnapshot {
            epoch_id: self.epoch_id,
            manifest_ver: 1,
            apps: vec![ManifestApp {
                id: SIM_NS_ID,
                ns: SIM_NS.to_string(),
                version: 1,
                states: vec![ManifestTopic {
                    id: 1,
                    name: "player".into(),
                    codec: CodecKind::MiniPack,
                    mode: None,
                }],
                events: vec![ManifestTopic {
                    id: 1,
                    name: "loot".into(),
                    codec: CodecKind::MiniPack,
                    mode: None,
                }],
                streams: vec![ManifestTopic {
                    id: 1,
                    name: "ah.snapshot".into(),
                    codec: CodecKind::MiniPack,
                    mode: Some(StreamMode::Ordered),
                }],
                queries: vec![
                    ManifestTopic {
                        id: QUERY_BAG_FREE_ID,
                        name: "bag.free".into(),
                        codec: CodecKind::MiniPack,
                        mode: None,
                    },
                    ManifestTopic {
                        id: QUERY_PING_ID,
                        name: "ping".into(),
                        codec: CodecKind::MiniPack,
                        mode: None,
                    },
                    ManifestTopic {
                        id: QUERY_LARGE_ID,
                        name: "large".into(),
                        codec: CodecKind::MiniPack,
                        mode: None,
                    },
                ],
                calls: vec![
                    ManifestTopic {
                        id: CALL_TRADE_ACCEPT_ID,
                        name: "trade.accept".into(),
                        codec: CodecKind::MiniPack,
                        mode: None,
                    },
                    ManifestTopic {
                        id: CALL_AH_SCAN_ID,
                        name: "ah.scan".into(),
                        codec: CodecKind::MiniPack,
                        mode: None,
                    },
                ],
            }],
            glyph_boxes: Vec::new(),
        }
    }

    fn enqueue_manifest(&mut self) {
        let raw = encode_manifest_minipack(&self.manifest_snapshot());
        self.data_queue.push_back(WirePacket {
            ns_id: 0,
            kind: PacketKind::Ctrl,
            priority: Priority::High,
            compressed: false,
            is_minipack: true,
            topic_id: 2,
            status_meta: 0,
            corr_id: 1,
            chunk_idx: 0,
            chunk_total: 1,
            payload: raw,
            msg_crc32: None,
        });
    }

    fn enqueue_response(
        &mut self,
        call_id: u16,
        ns_id: u8,
        topic_id: u8,
        status: ResponseStatus,
        payload: Vec<u8>,
        is_minipack: bool,
    ) {
        self.data_queue.push_front(WirePacket {
            ns_id,
            kind: PacketKind::Response,
            priority: Priority::Critical,
            compressed: false,
            is_minipack,
            topic_id,
            status_meta: status.to_wire_u8().unwrap_or(8),
            corr_id: call_id,
            chunk_idx: 0,
            chunk_total: 1,
            payload,
            msg_crc32: None,
        });
    }

    fn enqueue_large_response(&mut self, call_id: u16, drop_mid_chunk: bool) {
        let text = "WOW_BRIDGE_LARGE_PAYLOAD_CHUNK_SACK_OK_".repeat(60);
        let mp = minipack::encode(
            &MpValue::Map(vec![
                (MpValue::Str("size".into()), MpValue::UInt(text.len() as u64)),
                (MpValue::Str("data".into()), MpValue::Str(text)),
            ]),
            true,
        );
        let compressed = lz::compress(&mp);
        let msg_crc = crc32_ieee(&compressed);
        let chunk_size = (compressed.len() / 4).max(16);
        let slices: Vec<&[u8]> = compressed.chunks(chunk_size).collect();
        let total = slices.len() as u16;
        let mut cached = Vec::with_capacity(slices.len());

        for (i, slice) in slices.iter().enumerate() {
            let is_last = i + 1 == slices.len();
            let pkt = WirePacket {
                ns_id: SIM_NS_ID,
                kind: PacketKind::Response,
                priority: if i == 0 { Priority::High } else { Priority::Normal },
                compressed: true,
                is_minipack: true,
                topic_id: QUERY_LARGE_ID,
                status_meta: ResponseStatus::Ok.to_wire_u8().unwrap(),
                corr_id: call_id,
                chunk_idx: i as u16,
                chunk_total: total,
                payload: slice.to_vec(),
                msg_crc32: if is_last { Some(msg_crc) } else { None },
            };
            cached.push(pkt.clone());
            // Optionally drop chunk 1 on initial send to exercise SACK `/wb9 r` recovery!
            if !(drop_mid_chunk && total >= 3 && i == 1) {
                self.data_queue.push_back(pkt);
            }
        }
        self.sack_cache.insert(call_id, cached);
    }

    fn handle_uplink_line(&mut self, line: &str) {
        let Some(rest) = line.strip_prefix("/wb9 ") else {
            return;
        };
        let Some((body, hex_crc)) = rest.rsplit_once(" #") else {
            return;
        };
        if crc16_hex(body.as_bytes()) != hex_crc.to_ascii_lowercase() {
            return;
        }
        let mut parts = body.splitn(2, ' ');
        let op = parts.next().unwrap_or("");
        let tail = parts.next().unwrap_or("");

        match op {
            "q" => {
                let mut qparts = tail.splitn(2, ' ');
                let Ok(call_id) = qparts.next().unwrap_or("").parse::<u16>() else {
                    return;
                };
                let specs = qparts.next().unwrap_or("");
                for raw_spec in specs.split(';') {
                    let spec = raw_spec.trim();
                    let mut sp = spec.splitn(2, ' ');
                    let target = sp.next().unwrap_or("");
                    let tok = sp.next().unwrap_or("~");
                    let Some((ns, method)) = target.split_once(':') else {
                        continue;
                    };
                    let raw_params = decode_tok(tok);
                    self.dispatch_query(call_id, ns, method, &raw_params);
                }
            }
            "c" => {
                let toks: Vec<&str> = tail.splitn(4, ' ').collect();
                if toks.len() < 4 {
                    return;
                }
                let Ok(call_id) = toks[0].parse::<u16>() else {
                    return;
                };
                let Some((ns, method)) = toks[1].split_once(':') else {
                    return;
                };
                let flags = u8::from_str_radix(toks[2], 16).unwrap_or(0);
                let raw_params = decode_tok(toks[3]);
                self.dispatch_call(call_id, ns, method, flags, &raw_params);
            }
            "m" => {
                let toks: Vec<&str> = tail.splitn(5, ' ').collect();
                if toks.len() < 5 {
                    return;
                }
                let Ok(call_id) = toks[0].parse::<u16>() else {
                    return;
                };
                let Some((p_s, t_s)) = toks[1].split_once('/') else {
                    return;
                };
                let (Ok(part), Ok(total)) = (p_s.parse::<usize>(), t_s.parse::<usize>()) else {
                    return;
                };
                let Some((ns, method)) = toks[2].split_once(':') else {
                    return;
                };
                let flags = u8::from_str_radix(toks[3], 16).unwrap_or(0);
                let chunk = toks[4].to_string();

                let entry = self
                    .multipart
                    .entry(call_id)
                    .or_insert_with(|| MultipartBuffer {
                        total,
                        parts: HashMap::new(),
                        ns: ns.to_string(),
                        method: method.to_string(),
                        flags,
                    });
                entry.parts.insert(part, chunk);
                if entry.parts.len() == entry.total {
                    let buf = self.multipart.remove(&call_id).unwrap();
                    let mut full_b64 = String::new();
                    for i in 0..buf.total {
                        if let Some(s) = buf.parts.get(&i) {
                            full_b64.push_str(s);
                        }
                    }
                    let raw = decode_tok(&full_b64);
                    self.dispatch_call(call_id, &buf.ns, &buf.method, buf.flags, &raw);
                }
            }
            "r" => {
                let mut rparts = tail.splitn(2, ' ');
                let Ok(call_id) = rparts.next().unwrap_or("").parse::<u16>() else {
                    return;
                };
                let ranges = rparts.next().unwrap_or("");
                let indices = parse_ranges(ranges);
                if let Some(cached) = self.sack_cache.get(&call_id).cloned() {
                    for idx in indices {
                        if let Some(pkt) = cached.get(usize::from(idx)) {
                            self.data_queue.push_front(pkt.clone());
                        }
                    }
                }
            }
            "sync" => {
                self.enqueue_manifest();
            }
            _ => {}
        }
    }

    fn dispatch_query(&mut self, call_id: u16, ns: &str, method: &str, raw_params: &[u8]) {
        if ns != SIM_NS {
            let err = minipack::encode(
                &MpValue::Map(vec![(
                    MpValue::Str("error".into()),
                    MpValue::Str(format!("unknown ns: {ns}")),
                )]),
                true,
            );
            self.enqueue_response(call_id, 0, 0, ResponseStatus::NoHandler, err, true);
            return;
        }
        match method {
            "bag.free" => {
                let payload = minipack::encode(
                    &MpValue::Map(vec![
                        (MpValue::Str("free".into()), MpValue::UInt(42)),
                        (MpValue::Str("total".into()), MpValue::UInt(120)),
                    ]),
                    true,
                );
                self.enqueue_response(
                    call_id,
                    SIM_NS_ID,
                    QUERY_BAG_FREE_ID,
                    ResponseStatus::Ok,
                    payload,
                    true,
                );
            }
            "ping" => {
                let decoded = if raw_params.is_empty() {
                    MpValue::Null
                } else {
                    minipack::decode(raw_params).unwrap_or(MpValue::Bytes(raw_params.to_vec()))
                };
                let payload = minipack::encode(
                    &MpValue::Map(vec![
                        (MpValue::Str("pong".into()), MpValue::Bool(true)),
                        (MpValue::Str("echo".into()), decoded),
                    ]),
                    true,
                );
                self.enqueue_response(
                    call_id,
                    SIM_NS_ID,
                    QUERY_PING_ID,
                    ResponseStatus::Ok,
                    payload,
                    true,
                );
            }
            "large" => {
                let param_drop = minipack::decode(raw_params)
                    .ok()
                    .and_then(|v| match v.map_get("drop") {
                        Some(MpValue::Bool(b)) => Some(*b),
                        _ => None,
                    })
                    .unwrap_or(false);
                let do_drop = param_drop || self.drop_chunk_once;
                self.drop_chunk_once = false;
                self.enqueue_large_response(call_id, do_drop);
            }
            _ => {
                let err = minipack::encode(
                    &MpValue::Map(vec![(
                        MpValue::Str("error".into()),
                        MpValue::Str(format!("unknown query: {method}")),
                    )]),
                    true,
                );
                self.enqueue_response(call_id, SIM_NS_ID, 0, ResponseStatus::NoHandler, err, true);
            }
        }
    }

    fn dispatch_call(
        &mut self,
        call_id: u16,
        ns: &str,
        method: &str,
        flags: u8,
        raw_params: &[u8],
    ) {
        if ns != SIM_NS {
            let err = minipack::encode(
                &MpValue::Map(vec![(
                    MpValue::Str("error".into()),
                    MpValue::Str(format!("unknown ns: {ns}")),
                )]),
                true,
            );
            self.enqueue_response(call_id, 0, 0, ResponseStatus::NoHandler, err, true);
            return;
        }
        let allow_click = (flags & 0x01) != 0;
        let streaming = (flags & 0x02) != 0;

        match method {
            "trade.accept" => {
                if !allow_click {
                    let err = minipack::encode(
                        &MpValue::Map(vec![(
                            MpValue::Str("error".into()),
                            MpValue::Str("hardware click not authorized".into()),
                        )]),
                        true,
                    );
                    self.enqueue_response(
                        call_id,
                        SIM_NS_ID,
                        CALL_TRADE_ACCEPT_ID,
                        ResponseStatus::Rejected,
                        err,
                        true,
                    );
                    return;
                }
                self.pending_click = Some(PendingClickSim { call_id });
                let payload = minipack::encode(
                    &MpValue::Map(vec![
                        (MpValue::Str("x".into()), MpValue::UInt(5000)),
                        (MpValue::Str("y".into()), MpValue::UInt(5000)),
                        (MpValue::Str("ttl_ms".into()), MpValue::UInt(8000)),
                    ]),
                    true,
                );
                self.enqueue_response(
                    call_id,
                    SIM_NS_ID,
                    CALL_TRADE_ACCEPT_ID,
                    ResponseStatus::PendingClick,
                    payload,
                    true,
                );
            }
            "ah.scan" if streaming => {
                for batch_seq in 0u16..3u16 {
                    let is_final = batch_seq == 2;
                    let body = minipack::encode(
                        &MpValue::Map(vec![
                            (MpValue::Str("batch".into()), MpValue::UInt(u64::from(batch_seq))),
                            (MpValue::Str("items".into()), MpValue::UInt(10)),
                        ]),
                        true,
                    );
                    let mut payload = Vec::with_capacity(2 + body.len());
                    payload.extend_from_slice(&batch_seq.to_be_bytes());
                    payload.extend_from_slice(&body);
                    self.data_queue.push_back(WirePacket {
                        ns_id: SIM_NS_ID,
                        kind: PacketKind::CallStreamChunk,
                        priority: Priority::Normal,
                        compressed: false,
                        is_minipack: true,
                        topic_id: CALL_AH_SCAN_ID,
                        status_meta: if is_final {
                            ResponseStatus::StreamFinal.to_wire_u8().unwrap()
                        } else {
                            ResponseStatus::Ok.to_wire_u8().unwrap()
                        },
                        corr_id: call_id,
                        chunk_idx: 0,
                        chunk_total: 1,
                        payload,
                        msg_crc32: None,
                    });
                }
            }
            _ => {
                let decoded = if raw_params.is_empty() {
                    MpValue::Null
                } else {
                    minipack::decode(raw_params).unwrap_or(MpValue::Bytes(raw_params.to_vec()))
                };
                let payload = minipack::encode(
                    &MpValue::Map(vec![
                        (MpValue::Str("method".into()), MpValue::Str(method.into())),
                        (MpValue::Str("params".into()), decoded),
                    ]),
                    true,
                );
                self.enqueue_response(
                    call_id,
                    SIM_NS_ID,
                    CALL_TRADE_ACCEPT_ID,
                    ResponseStatus::Ok,
                    payload,
                    true,
                );
            }
        }
    }

    fn handle_hardware_click(&mut self) {
        if let Some(pending) = self.pending_click.take() {
            let payload = minipack::encode(
                &MpValue::Map(vec![
                    (MpValue::Str("accepted".into()), MpValue::Bool(true)),
                    (MpValue::Str("clicked".into()), MpValue::Bool(true)),
                ]),
                true,
            );
            self.enqueue_response(
                pending.call_id,
                SIM_NS_ID,
                CALL_TRADE_ACCEPT_ID,
                ResponseStatus::Ok,
                payload,
                true,
            );
        }
    }

    fn render_next_frame(&mut self) {
        self.tick_count += 1;
        self.ctrl_seq = self.ctrl_seq.wrapping_add(1);
        self.fast_seq = self.fast_seq.wrapping_add(1);

        // Periodically emit Manifest, Heartbeat (addon queue telemetry), Event, and Stream messages.
        if self.tick_count.is_multiple_of(30) {
            self.enqueue_manifest();
        }
        if self.tick_count.is_multiple_of(15) {
            let pending_bytes: usize = self.data_queue.iter().map(|p| p.payload.len() + 12).sum();
            let hb = minipack::encode(
                &MpValue::Map(vec![
                    (MpValue::Str("epoch".into()), MpValue::UInt(u64::from(self.epoch_id))),
                    (
                        MpValue::Str("queue_packets".into()),
                        MpValue::UInt(self.data_queue.len() as u64),
                    ),
                    (
                        MpValue::Str("queue_bytes".into()),
                        MpValue::UInt(pending_bytes as u64),
                    ),
                    (MpValue::Str("dropped_packets".into()), MpValue::UInt(0)),
                    (MpValue::Str("data_tier".into()), MpValue::Str("M".into())),
                ]),
                true,
            );
            self.data_queue.push_back(WirePacket {
                ns_id: 0,
                kind: PacketKind::Ctrl,
                priority: Priority::High,
                compressed: false,
                is_minipack: true,
                topic_id: 1,
                status_meta: 0,
                corr_id: self.ctrl_seq,
                chunk_idx: 0,
                chunk_total: 1,
                payload: hb,
                msg_crc32: None,
            });
        }
        if self.tick_count.is_multiple_of(8) {
            self.event_seq = self.event_seq.wrapping_add(1).max(1);
            let ev_payload = minipack::encode(
                &MpValue::Map(vec![
                    (MpValue::Str("item".into()), MpValue::UInt(6532)),
                    (MpValue::Str("seq".into()), MpValue::UInt(u64::from(self.event_seq))),
                ]),
                true,
            );
            // Push with repeat=2 to also verify Event deduplication end-to-end!
            for rep in 0..2u8 {
                self.data_queue.push_back(WirePacket {
                    ns_id: SIM_NS_ID,
                    kind: PacketKind::Event,
                    priority: Priority::High,
                    compressed: false,
                    is_minipack: true,
                    topic_id: 1,
                    status_meta: rep,
                    corr_id: self.event_seq,
                    chunk_idx: 0,
                    chunk_total: 1,
                    payload: ev_payload.clone(),
                    msg_crc32: None,
                });
            }
        }
        if self.tick_count.is_multiple_of(12) {
            self.stream_seq = self.stream_seq.wrapping_add(1).max(1);
            let st_payload = minipack::encode(
                &MpValue::Map(vec![
                    (MpValue::Str("price".into()), MpValue::UInt(12500 + u64::from(self.stream_seq))),
                    (MpValue::Str("qty".into()), MpValue::UInt(200)),
                ]),
                true,
            );
            self.data_queue.push_back(WirePacket {
                ns_id: SIM_NS_ID,
                kind: PacketKind::Stream,
                priority: Priority::Normal,
                compressed: false,
                is_minipack: true,
                topic_id: 1,
                status_meta: 0,
                corr_id: self.stream_seq,
                chunk_idx: 0,
                chunk_total: 1,
                payload: st_payload,
                msg_crc32: None,
            });
        }

        let beacon = ControlBeacon {
            proto_ver: 1,
            flags: ControlFlags {
                active: true,
                error: false,
                toggle: (self.tick_count & 1) != 0,
                uplink_ready: true,
                cmd_box_open: false,
                chat_open: false,
            },
            epoch_id: self.epoch_id,
            ctrl_seq: self.ctrl_seq,
            layout_gen: 1,
            lanes: vec![self.fast_lane, self.data_lane, self.aux_lane],
        };

        let player_mp = minipack::encode(
            &MpValue::Map(vec![
                (MpValue::Str("hp".into()), MpValue::UInt(100)),
                (MpValue::Str("tick".into()), MpValue::UInt(self.tick_count)),
                (
                    MpValue::Str("combat".into()),
                    MpValue::Bool((self.tick_count & 1) == 0),
                ),
            ]),
            true,
        );
        let fast_raw = encode_fast_frame(
            1,
            self.fast_seq,
            &[RawFastSlot {
                ns_id: SIM_NS_ID,
                slot_id: 1,
                codec: CodecKind::MiniPack,
                data: player_mp,
            }],
        );

        let mut data_pkts = Vec::new();
        if let Some(pkt) = self.data_queue.pop_front() {
            self.pkt_block_seq = self.pkt_block_seq.wrapping_add(1).max(1);
            data_pkts.push(pkt);
        }
        let data_raw = encode_data_frame(1, self.pkt_block_seq, &data_pkts);

        let beacon_img = render_beacon_image(&beacon, BEACON_CELL_PX);
        let fast_img = render_lane_image(&self.fast_lane, &fast_raw);
        let data_img = render_lane_image(&self.data_lane, &data_raw);
        let aux_img = RgbImage::new_filled(16, 8, [42, 128, 210]);

        let patches = [
            (BEACON_X, BEACON_Y, &beacon_img),
            (
                (BEACON_X as i32 + i32::from(self.fast_lane.offset_x_px)) as u32,
                (BEACON_Y as i32 + i32::from(self.fast_lane.offset_y_px)) as u32,
                &fast_img,
            ),
            (
                (BEACON_X as i32 + i32::from(self.data_lane.offset_x_px)) as u32,
                (BEACON_Y as i32 + i32::from(self.data_lane.offset_y_px)) as u32,
                &data_img,
            ),
            (
                (BEACON_X as i32 + i32::from(self.aux_lane.offset_x_px)) as u32,
                (BEACON_Y as i32 + i32::from(self.aux_lane.offset_y_px)) as u32,
                &aux_img,
            ),
        ];
        self.capture.push_composited(&patches, self.distortion);
    }
}

/// Capture backend backed by the live synthetic optical WoW simulator.
pub struct SyntheticSimCapture {
    world: Arc<Mutex<SyntheticWorld>>,
}

impl CaptureBackend for SyntheticSimCapture {
    fn backend_name(&self) -> &'static str {
        "synthetic-sim"
    }

    fn grab(&mut self, region: Option<Region>) -> WbResult<RgbImage> {
        let mut world = self.world.lock().unwrap();
        world.render_next_frame();
        world.capture.grab(region)
    }

    fn window_info(&mut self) -> WbResult<Option<WindowInfo>> {
        let mut world = self.world.lock().unwrap();
        world.capture.window_info()
    }

    fn screen_size(&mut self) -> WbResult<(u32, u32)> {
        let mut world = self.world.lock().unwrap();
        world.capture.screen_size()
    }
}

/// Uplink injector backed by `wb_input::MockInjector` (full safety validation + chunking)
/// wired directly into the synthetic WoW addon simulator.
pub struct SyntheticSimInjector {
    world: Arc<Mutex<SyntheticWorld>>,
    mock: MockInjector,
}

impl UplinkInjector for SyntheticSimInjector {
    fn injector_name(&self) -> &'static str {
        "synthetic-sim-injector"
    }

    fn send_command_line(
        &mut self,
        line: &str,
        check_ready: &mut dyn FnMut() -> bool,
    ) -> WbResult<()> {
        self.mock.send_command_line(line, check_ready)?;
        self.world.lock().unwrap().handle_uplink_line(line);
        Ok(())
    }

    fn click_client_ratio(
        &mut self,
        target: ClickTarget,
        check_ready: &mut dyn FnMut() -> bool,
    ) -> WbResult<()> {
        let rect = self
            .world
            .lock()
            .unwrap()
            .capture
            .window_info()?
            .map(|w| w.client_rect)
            .unwrap_or(target.expected_client_rect);
        self.mock.set_client_rect(rect);
        self.mock.click_client_ratio(target, check_ready)?;
        self.world.lock().unwrap().handle_hardware_click();
        Ok(())
    }

    fn press_key(
        &mut self,
        spec: &KeyPressSpec,
        check_ready: &mut dyn FnMut() -> bool,
    ) -> WbResult<()> {
        self.mock.press_key(spec, check_ready)
    }

    fn is_kill_switch_pressed(&self) -> bool {
        self.mock.is_kill_switch_pressed()
    }

    fn release_all(&mut self) {
        self.mock.release_all();
    }
}

/// Create a linked `(CaptureBackend, UplinkInjector)` synthetic E2E simulation pair.
pub fn create_synthetic_pair(
    drop_chunk_once: bool,
) -> (Box<dyn CaptureBackend>, Box<dyn UplinkInjector>) {
    let world = Arc::new(Mutex::new(SyntheticWorld::new(drop_chunk_once)));
    let capture = Box::new(SyntheticSimCapture {
        world: Arc::clone(&world),
    });
    let injector = Box::new(SyntheticSimInjector {
        world,
        mock: MockInjector::new().with_client_rect(Region {
            x: 0,
            y: 0,
            width: 640,
            height: 360,
        }),
    });
    (capture, injector)
}

fn decode_tok(tok: &str) -> Vec<u8> {
    if tok.is_empty() || tok == "~" {
        Vec::new()
    } else {
        base64url_decode(tok).unwrap_or_default()
    }
}

fn parse_ranges(ranges: &str) -> Vec<u16> {
    let mut out = Vec::new();
    for tok in ranges.split(',') {
        if let Some((a_s, b_s)) = tok.split_once('-') {
            if let (Ok(a), Ok(b)) = (a_s.parse::<u16>(), b_s.parse::<u16>()) {
                if a <= b && (b - a) < 512 {
                    for i in a..=b {
                        out.push(i);
                    }
                }
            }
        } else if let Ok(v) = tok.parse::<u16>() {
            out.push(v);
        }
    }
    out
}
