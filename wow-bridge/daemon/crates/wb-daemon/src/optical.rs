use std::time::{Instant, SystemTime, UNIX_EPOCH};

use tracing::{debug, info, warn};
use wb_glyph::GlyphDecoder;
use wb_proto::frame::{decode_data_frame, decode_fast_frame};
use wb_proto::minipack::{self, MpValue};
use wb_proto::optical::{
    decode_beacon_at, decode_lane_bytes, locate_beacon, LockedBeacon, BEACON_COLS, BEACON_ROWS,
};
use wb_proto::reassembly::{CompletedMessage, DataReassembler};
use wb_types::capture::{CaptureBackend, Region, RgbImage};
use wb_types::ipc::{ChannelMetrics, ServerMsg, StateSlotEntry};
use wb_types::proto::{ControlBeacon, LaneDescriptor, LaneType, ManifestSnapshot, PacketKind};
use wb_types::tray::LockState;
use wb_types::WbError;

use crate::manifest::ManifestRegistry;
use crate::metrics::{evaluate_congestion, RollingWindow};

const BEACON_TOLERANCE: f32 = 75.0;
const MAX_CONSECUTIVE_MISSES: u32 = 12;
const CTRL_HEARTBEAT_TOPIC_ID: u8 = 1;
const CTRL_MANIFEST_TOPIC_ID: u8 = 2;

/// Output of a single optical capture + decode tick.
#[derive(Debug, Default)]
pub struct OpticalTickOutput {
    pub state_frame: Option<ServerMsg>,
    pub completed: Vec<CompletedMessage>,
    pub aux_rois: Vec<ServerMsg>,
    pub glyph_delta: Option<ServerMsg>,
    pub manifest_updated: Option<ManifestSnapshot>,
    pub response_progress: Vec<(u16, u16, u16)>,
    pub block_loss_delta: u64,
    pub epoch_changed: bool,
}

/// Live optical status snapshot exported to `IpcHub`, `TrayController`, and `LiveUplinkGate`.
#[derive(Debug, Clone)]
pub struct OpticalTelemetry {
    pub lock_state: LockState,
    pub foreground_ok: bool,
    pub client_rect: Option<Region>,
    pub chat_open: bool,
    pub cmd_box_open: bool,
    pub uplink_ready: bool,
    pub fps: f32,
    pub crc_pass_rate: f32,
    pub kbps: f32,
    pub frames_dropped: u64,
    pub active_lanes: Vec<LaneDescriptor>,
    pub last_error: Option<String>,
}

impl Default for OpticalTelemetry {
    fn default() -> Self {
        Self {
            lock_state: LockState::Idle,
            foreground_ok: false,
            client_rect: None,
            chat_open: false,
            cmd_box_open: false,
            uplink_ready: false,
            fps: 0.0,
            crc_pass_rate: 1.0,
            kbps: 0.0,
            frames_dropped: 0,
            active_lanes: Vec::new(),
            last_error: None,
        }
    }
}

/// Extra daemon-level stats merged into `ChannelMetrics`.
#[derive(Debug, Clone, Default)]
pub struct ExtraMetricsInput {
    pub capture_backend: String,
    pub uplink_queue_depth: usize,
    pub pending_rpc_count: usize,
    pub sack_retransmits: u64,
    pub uplink_inject_ms_avg: f32,
    pub rpc_rtt_ms_last: f32,
    pub rpc_rtt_ms_avg: f32,
    pub rpc_rtt_ms_p95: f32,
    pub ipc_evicted_clients: u64,
}

pub struct OpticalEngine {
    started_at: Instant,
    lock_state: LockState,
    locked_beacon: Option<LockedBeacon>,
    last_beacon: Option<ControlBeacon>,
    last_epoch_id: Option<u16>,
    last_fast_seq: Option<u16>,
    last_state_at: Option<Instant>,
    consecutive_misses: u32,
    paused: bool,

    pub reassembler: DataReassembler,
    pub manifest: ManifestRegistry,
    pub glyph: GlyphDecoder,

    // Rolling 0.5s rate window counters
    window_start: Instant,
    window_frames: u32,
    window_fast_frames: u32,
    window_fast_bytes: usize,
    window_data_blocks: u32,
    window_data_bytes: usize,
    window_aux_frames: u32,
    window_crc_ok: u32,
    window_crc_fail: u32,
    window_lost_blocks: u64,
    window_addon_drops: u64,

    // Computed rolling rates
    fps: f32,
    crc_pass_rate: f32,
    kbps: f32,
    fast_hz: f32,
    fast_kbps: f32,
    data_blocks_per_sec: f32,
    data_kbps: f32,
    aux_roi_hz: f32,
    recent_lost_blocks: u64,
    recent_addon_drops: u64,
    frames_dropped: u64,

    // Latency distributions
    capture_us_win: RollingWindow,
    decode_us_win: RollingWindow,
    pipeline_ms_win: RollingWindow,
    state_interval_ms_win: RollingWindow,

    // Addon-side TX queue telemetry (from CTRL_HEARTBEAT)
    addon_queue_packets: u32,
    addon_queue_bytes: u32,
    addon_dropped_packets: u64,
    addon_data_tier: String,

    foreground_ok: bool,
    client_rect: Option<Region>,
    last_error: Option<String>,
    emit_aux_roi: bool,
}

impl Default for OpticalEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl OpticalEngine {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            started_at: now,
            lock_state: LockState::Searching,
            locked_beacon: None,
            last_beacon: None,
            last_epoch_id: None,
            last_fast_seq: None,
            last_state_at: None,
            consecutive_misses: 0,
            paused: false,
            reassembler: DataReassembler::default(),
            manifest: ManifestRegistry::default(),
            glyph: GlyphDecoder::new(),
            window_start: now,
            window_frames: 0,
            window_fast_frames: 0,
            window_fast_bytes: 0,
            window_data_blocks: 0,
            window_data_bytes: 0,
            window_aux_frames: 0,
            window_crc_ok: 0,
            window_crc_fail: 0,
            window_lost_blocks: 0,
            window_addon_drops: 0,
            fps: 0.0,
            crc_pass_rate: 1.0,
            kbps: 0.0,
            fast_hz: 0.0,
            fast_kbps: 0.0,
            data_blocks_per_sec: 0.0,
            data_kbps: 0.0,
            aux_roi_hz: 0.0,
            recent_lost_blocks: 0,
            recent_addon_drops: 0,
            frames_dropped: 0,
            capture_us_win: RollingWindow::new(64),
            decode_us_win: RollingWindow::new(64),
            pipeline_ms_win: RollingWindow::new(64),
            state_interval_ms_win: RollingWindow::new(64),
            addon_queue_packets: 0,
            addon_queue_bytes: 0,
            addon_dropped_packets: 0,
            addon_data_tier: "OFF".to_string(),
            foreground_ok: false,
            client_rect: None,
            last_error: None,
            emit_aux_roi: true,
        }
    }

    /// Gate raw `ServerMsg::AuxRoi` RGB frame emission so `wb-glyph` decoding avoids
    /// per-frame `rgb.clone()` whenever no IPC client subscribes to raw `include_aux_roi`.
    pub fn set_emit_aux_roi(&mut self, emit: bool) {
        self.emit_aux_roi = emit;
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if paused {
            self.lock_state = LockState::Paused;
            self.fps = 0.0;
            self.kbps = 0.0;
            self.fast_hz = 0.0;
            self.fast_kbps = 0.0;
            self.data_blocks_per_sec = 0.0;
            self.data_kbps = 0.0;
            self.aux_roi_hz = 0.0;
        } else {
            self.lock_state = if self.locked_beacon.is_some() {
                LockState::Locked
            } else {
                LockState::Searching
            };
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    fn clear_beacon_lock(&mut self) {
        self.locked_beacon = None;
        self.last_beacon = None;
        self.consecutive_misses = 0;
    }

    fn record_locked_miss(&mut self) {
        self.frames_dropped += 1;
        self.consecutive_misses += 1;
        if self.consecutive_misses >= MAX_CONSECUTIVE_MISSES {
            warn!(misses = self.consecutive_misses, "lost Control Beacon lock; returning to Searching");
            self.clear_beacon_lock();
            self.lock_state = LockState::Searching;
        }
    }

    pub fn force_relocate(&mut self) {
        self.clear_beacon_lock();
        if !self.paused {
            self.lock_state = LockState::Searching;
        }
        info!("optical beacon relocate requested");
    }

    pub fn telemetry(&self) -> OpticalTelemetry {
        let (chat_open, cmd_box_open, uplink_ready, active_lanes) =
            if let Some(b) = &self.last_beacon {
                (
                    b.flags.chat_open,
                    b.flags.cmd_box_open,
                    b.flags.uplink_ready,
                    b.lanes.clone(),
                )
            } else {
                (false, false, false, Vec::new())
            };

        OpticalTelemetry {
            lock_state: self.lock_state,
            foreground_ok: self.foreground_ok,
            client_rect: self.client_rect,
            chat_open,
            cmd_box_open,
            uplink_ready,
            fps: self.fps,
            crc_pass_rate: self.crc_pass_rate,
            kbps: self.kbps,
            frames_dropped: self.frames_dropped,
            active_lanes,
            last_error: self.last_error.clone(),
        }
    }

    pub fn build_channel_metrics(&self, extra: ExtraMetricsInput) -> ChannelMetrics {
        let mut metrics = ChannelMetrics {
            capture_backend: extra.capture_backend,
            capture_us_avg: self.capture_us_win.avg().round() as u32,
            capture_us_p95: self.capture_us_win.p95().round() as u32,
            decode_us_avg: self.decode_us_win.avg().round() as u32,
            fast_hz: self.fast_hz,
            fast_kbps: self.fast_kbps,
            data_blocks_per_sec: self.data_blocks_per_sec,
            data_kbps: self.data_kbps,
            aux_roi_hz: self.aux_roi_hz,
            pipeline_delay_ms_avg: self.pipeline_ms_win.avg(),
            pipeline_delay_ms_p95: self.pipeline_ms_win.p95(),
            state_interval_ms_avg: self.state_interval_ms_win.avg(),
            state_interval_ms_p95: self.state_interval_ms_win.p95(),
            uplink_inject_ms_avg: extra.uplink_inject_ms_avg,
            rpc_rtt_ms_last: extra.rpc_rtt_ms_last,
            rpc_rtt_ms_avg: extra.rpc_rtt_ms_avg,
            rpc_rtt_ms_p95: extra.rpc_rtt_ms_p95,
            blocks_accepted: self.reassembler.blocks_accepted,
            blocks_duplicated: self.reassembler.blocks_duplicated,
            blocks_lost_est: self.reassembler.blocks_lost_est,
            reassembly_in_flight: self.reassembler.pending_count(),
            reassembly_corrupt: self.reassembler.messages_corrupt,
            reassembly_expired: self.reassembler.messages_expired,
            addon_queue_packets: self.addon_queue_packets,
            addon_queue_bytes: self.addon_queue_bytes,
            addon_dropped_packets: self.addon_dropped_packets,
            addon_data_tier: self.addon_data_tier.clone(),
            uplink_queue_depth: extra.uplink_queue_depth,
            pending_rpc_count: extra.pending_rpc_count,
            sack_retransmits: extra.sack_retransmits,
            ipc_evicted_clients: extra.ipc_evicted_clients,
            glyph_available: self.glyph.is_available(),
            glyph_rev: self.glyph.rev(),
            glyph_modules: self.glyph.modules().len(),
            glyph_cache_hit_rate: {
                let (hits, misses) = self.glyph.cache_stats();
                let total = hits + misses;
                if total > 0 {
                    (hits as f32) / (total as f32)
                } else {
                    0.0
                }
            },
            ..ChannelMetrics::default()
        };
        evaluate_congestion(
            &mut metrics,
            self.crc_pass_rate,
            self.recent_lost_blocks,
            self.recent_addon_drops,
        );
        metrics
    }

    /// Execute one capture + optical decode cycle.
    pub fn tick(&mut self, backend: &mut dyn CaptureBackend) -> OpticalTickOutput {
        let mut out = OpticalTickOutput::default();
        if self.paused {
            self.lock_state = LockState::Paused;
            return out;
        }

        // 1. Poll target window presence / foreground state / geometry.
        let target = if self.locked_beacon.is_some() {
            backend.window_info()
        } else {
            backend.next_search_target()
        };
        match target {
            Ok(Some(info)) => {
                self.foreground_ok = info.is_foreground;
                self.client_rect = Some(info.client_rect);
            }
            Ok(None) => {
                self.foreground_ok = false;
                self.client_rect = None;
                self.clear_beacon_lock();
                self.lock_state = LockState::Idle;
                self.last_error = None;
                self.roll_metrics(false);
                return out;
            }
            Err(WbError::PermissionDenied(msg)) => {
                self.foreground_ok = false;
                self.client_rect = None;
                self.clear_beacon_lock();
                self.lock_state = LockState::Error;
                self.last_error = Some(format!("permission denied: {msg}"));
                return out;
            }
            Err(e) => {
                self.foreground_ok = false;
                self.client_rect = None;
                self.clear_beacon_lock();
                self.lock_state = LockState::Searching;
                self.last_error = Some(e.to_string());
                self.roll_metrics(false);
                return out;
            }
        }

        let tick_start = Instant::now();
        let now_sec = self.started_at.elapsed().as_secs_f64();
        let captured_at_ns = now_unix_ns();
        let prev_lost_est = self.reassembler.blocks_lost_est;

        // 2. Acquire either a tight locked ROI or a full frame for beacon discovery.
        if let Some(lock) = self.locked_beacon {
            let roi = self.compute_locked_roi(backend, lock);
            let t_cap = Instant::now();
            match backend.grab(roi) {
                Ok(img) => {
                    self.capture_us_win.push(t_cap.elapsed().as_secs_f32() * 1_000_000.0);
                    self.last_error = None;
                    let origin = roi.map(|r| (r.x, r.y)).unwrap_or((0, 0));
                    let local_lock = LockedBeacon {
                        x: (i64::from(lock.x) - i64::from(origin.0)).max(0) as u32,
                        y: (i64::from(lock.y) - i64::from(origin.1)).max(0) as u32,
                        cell_px: lock.cell_px,
                    };
                    let t_dec = Instant::now();
                    if let Some((mut beacon, mut cal)) =
                        decode_beacon_at(&img, local_lock, BEACON_TOLERANCE)
                    {
                        let mut active_img = img;
                        let mut active_lock = local_lock;
                        // Same-tick ROI expansion: if WoW dynamically enabled/upscaled a lane
                        // (e.g. DATA OFF -> S/M/L or AUX_ROI appeared) beyond the previous ROI,
                        // immediately re-grab the expanded ROI so the transition block is not lost.
                        if roi.is_some() && !lanes_fit_in_image(active_lock, &beacon, &active_img) {
                            let expanded_roi =
                                self.compute_roi_for_beacon(backend, lock, Some(&beacon));
                            if expanded_roi != roi {
                                let t_regrab = Instant::now();
                                if let Ok(img2) = backend.regrab(expanded_roi) {
                                    self.capture_us_win
                                        .push(t_regrab.elapsed().as_secs_f32() * 1_000_000.0);
                                    let origin2 =
                                        expanded_roi.map(|r| (r.x, r.y)).unwrap_or((0, 0));
                                    let lock2 = LockedBeacon {
                                        x: (i64::from(lock.x) - i64::from(origin2.0)).max(0) as u32,
                                        y: (i64::from(lock.y) - i64::from(origin2.1)).max(0) as u32,
                                        cell_px: lock.cell_px,
                                    };
                                    if let Some((beacon2, cal2)) =
                                        decode_beacon_at(&img2, lock2, BEACON_TOLERANCE)
                                    {
                                        active_img = img2;
                                        active_lock = lock2;
                                        beacon = beacon2;
                                        cal = cal2;
                                        debug!(
                                            lanes = beacon.lanes.len(),
                                            roi_w = active_img.width,
                                            roi_h = active_img.height,
                                            "same-tick ROI expanded for dynamic lane"
                                        );
                                    }
                                }
                            }
                        }
                        self.consecutive_misses = 0;
                        self.lock_state = LockState::Locked;
                        self.window_crc_ok += 1;
                        self.process_locked_frame(
                            &active_img,
                            active_lock,
                            beacon,
                            &cal,
                            now_sec,
                            captured_at_ns,
                            &mut out,
                        );
                        self.decode_us_win
                            .push(t_dec.elapsed().as_secs_f32() * 1_000_000.0);
                        self.pipeline_ms_win
                            .push(tick_start.elapsed().as_secs_f32() * 1000.0);
                    } else {
                        self.window_crc_fail += 1;
                        self.record_locked_miss();
                    }
                    self.roll_metrics(true);
                }
                Err(WbError::CapturePending) => self.roll_metrics(false),
                Err(WbError::PermissionDenied(msg)) => {
                    self.clear_beacon_lock();
                    self.lock_state = LockState::Error;
                    self.last_error = Some(format!("permission denied: {msg}"));
                }
                Err(WbError::CaptureOutOfBounds(_)) => {
                    self.clear_beacon_lock();
                    self.lock_state = LockState::Searching;
                }
                Err(e) => {
                    self.record_locked_miss();
                    self.last_error = Some(e.to_string());
                    debug!(error = %e, "transient locked ROI capture failure");
                    self.roll_metrics(false);
                }
            }
        } else {
            self.lock_state = LockState::Searching;
            let t_cap = Instant::now();
            match backend.grab(None) {
                Ok(img) => {
                    self.capture_us_win.push(t_cap.elapsed().as_secs_f32() * 1_000_000.0);
                    self.last_error = None;
                    let t_dec = Instant::now();
                    if let Some((lock, beacon, cal)) = locate_beacon(&img, BEACON_TOLERANCE) {
                        info!(
                            x = lock.x,
                            y = lock.y,
                            cell_px = lock.cell_px,
                            epoch = beacon.epoch_id,
                            lanes = beacon.lanes.len(),
                            "locked onto WowBridge Control Beacon"
                        );
                        self.locked_beacon = Some(lock);
                        self.consecutive_misses = 0;
                        self.lock_state = LockState::Locked;
                        self.window_crc_ok += 1;
                        self.process_locked_frame(
                            &img,
                            lock,
                            beacon,
                            &cal,
                            now_sec,
                            captured_at_ns,
                            &mut out,
                        );
                        self.decode_us_win
                            .push(t_dec.elapsed().as_secs_f32() * 1_000_000.0);
                        self.pipeline_ms_win
                            .push(tick_start.elapsed().as_secs_f32() * 1000.0);
                    }
                    self.roll_metrics(true);
                }
                Err(WbError::CapturePending) => self.roll_metrics(false),
                Err(WbError::PermissionDenied(msg)) => {
                    self.lock_state = LockState::Error;
                    self.last_error = Some(format!("permission denied: {msg}"));
                }
                Err(e) => {
                    self.last_error = Some(e.to_string());
                    debug!(error = %e, "transient full-frame capture failure");
                }
            }
        }

        let loss_delta = self
            .reassembler
            .blocks_lost_est
            .saturating_sub(prev_lost_est);
        self.window_lost_blocks += loss_delta;
        out.block_loss_delta = loss_delta;
        out.response_progress = self.reassembler.all_response_progress();
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn process_locked_frame(
        &mut self,
        img: &RgbImage,
        local_lock: LockedBeacon,
        beacon: ControlBeacon,
        cal: &wb_proto::optical::ColorCalibration,
        now_sec: f64,
        captured_at_ns: u64,
        out: &mut OpticalTickOutput,
    ) {
        if let Some(prev_epoch) = self.last_epoch_id {
            if prev_epoch != beacon.epoch_id {
                info!(
                    old_epoch = prev_epoch,
                    new_epoch = beacon.epoch_id,
                    "ControlBeacon epoch changed; resetting reassembler"
                );
                self.reassembler.reset();
                self.glyph.reset();
                self.last_fast_seq = None;
                self.last_state_at = None;
                out.epoch_changed = true;
            }
        }
        self.last_epoch_id = Some(beacon.epoch_id);

        let ox = local_lock.x as i32;
        let oy = local_lock.y as i32;

        let mut has_data_lane = false;
        let mut has_aux_roi = false;
        for lane in &beacon.lanes {
            match lane.lane_type {
                LaneType::Fast => match decode_lane_bytes(img, ox, oy, lane, cal) {
                    Ok(raw) => match decode_fast_frame(&raw) {
                        Ok(fast) => {
                            self.window_crc_ok += 1;
                            if fast.layout_gen == beacon.layout_gen
                                && self.last_fast_seq != Some(fast.fast_seq)
                            {
                                let now = Instant::now();
                                if let Some(prev) = self.last_state_at {
                                    self.state_interval_ms_win
                                        .push(now.duration_since(prev).as_secs_f32() * 1000.0);
                                }
                                self.last_state_at = Some(now);
                                self.last_fast_seq = Some(fast.fast_seq);
                                self.window_fast_frames += 1;
                                self.window_fast_bytes += raw.len();
                                let slots = fast
                                    .slots
                                    .into_iter()
                                    .map(|s| StateSlotEntry {
                                        ns: self.manifest.ns_name(s.ns_id),
                                        name: self.manifest.state_name(s.ns_id, s.slot_id),
                                        ns_id: s.ns_id,
                                        slot_id: s.slot_id,
                                        codec: s.codec,
                                        payload: s.data,
                                    })
                                    .collect();
                                out.state_frame = Some(ServerMsg::StateFrame {
                                    fast_seq: fast.fast_seq,
                                    captured_at_ns,
                                    chat_open: beacon.flags.chat_open,
                                    cmd_box_open: beacon.flags.cmd_box_open,
                                    slots,
                                });
                            }
                        }
                        Err(e) => {
                            self.window_crc_fail += 1;
                            debug!(error = %e, "FAST lane CRC/decode miss");
                        }
                    },
                    Err(e) => {
                        debug!(error = %e, "FAST lane sample out-of-bounds");
                    }
                },
                LaneType::Data => {
                    has_data_lane = true;
                    if self.addon_data_tier == "OFF" {
                        self.addon_data_tier = format!("{}x{}", lane.cols, lane.rows);
                    }
                    match decode_lane_bytes(img, ox, oy, lane, cal) {
                        Ok(raw) => match decode_data_frame(&raw) {
                            Ok(data_frame) => {
                                self.window_crc_ok += 1;
                                if data_frame.layout_gen == beacon.layout_gen {
                                    let prev_acc = self.reassembler.blocks_accepted;
                                    let msgs = self.reassembler.feed_frame(data_frame, now_sec);
                                    if self.reassembler.blocks_accepted > prev_acc {
                                        self.window_data_blocks += 1;
                                        self.window_data_bytes += raw.len();
                                    }
                                    for msg in msgs {
                                        if msg.kind == PacketKind::Ctrl && msg.ns_id == 0 {
                                            match msg.topic_id {
                                                CTRL_MANIFEST_TOPIC_ID => {
                                                    match self.manifest.apply_wire_payload(&msg.payload)
                                                    {
                                                        Ok(Some(snap)) => {
                                                            info!(
                                                                ver = snap.manifest_ver,
                                                                apps = snap.apps.len(),
                                                                "updated WowBridge symbol manifest"
                                                            );
                                                            out.manifest_updated = Some(snap);
                                                        }
                                                        Ok(None) => {}
                                                        Err(e) => {
                                                            warn!(error = %e, "failed to parse CTRL_MANIFEST");
                                                        }
                                                    }
                                                }
                                                CTRL_HEARTBEAT_TOPIC_ID => {
                                                    self.apply_heartbeat_payload(&msg.payload);
                                                }
                                                _ => {}
                                            }
                                        } else {
                                            out.completed.push(msg);
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                self.window_crc_fail += 1;
                                debug!(error = %e, "DATA lane CRC/decode miss");
                            }
                        },
                        Err(e) => {
                            debug!(error = %e, "DATA lane sample out-of-bounds");
                        }
                    }
                }
                LaneType::AuxRoi => {
                    has_aux_roi = true;
                    if let Some(rgb) = extract_sub_rgb(img, ox, oy, lane) {
                        self.window_aux_frames += 1;
                        let aux_img = RgbImage {
                            width: lane.width_px(),
                            height: lane.height_px(),
                            data: rgb,
                        };
                        if let Some(diff) =
                            self.glyph
                                .decode_frame(&aux_img, &self.manifest.snapshot().glyph_boxes)
                        {
                            out.glyph_delta = Some(ServerMsg::GlyphDelta {
                                base_rev: diff.base_rev,
                                rev: diff.rev,
                                captured_at_ns,
                                available: diff.available,
                                updated: diff.updated,
                                removed: diff.removed,
                            });
                        }
                        if self.emit_aux_roi {
                            out.aux_rois.push(ServerMsg::AuxRoi {
                                lane_id: lane.lane_id,
                                captured_at_ns,
                                width: aux_img.width,
                                height: aux_img.height,
                                offset_x_px: lane.offset_x_px,
                                offset_y_px: lane.offset_y_px,
                                rgb: aux_img.data,
                            });
                        }
                    }
                }
            }
        }

        if !has_aux_roi {
            if let Some(diff) = self.glyph.mark_unavailable() {
                out.glyph_delta = Some(ServerMsg::GlyphDelta {
                    base_rev: diff.base_rev,
                    rev: diff.rev,
                    captured_at_ns,
                    available: diff.available,
                    updated: diff.updated,
                    removed: diff.removed,
                });
            }
        }

        if !has_data_lane {
            self.addon_data_tier = "OFF".to_string();
            self.addon_queue_packets = 0;
            self.addon_queue_bytes = 0;
        }

        self.last_beacon = Some(beacon);
    }

    fn apply_heartbeat_payload(&mut self, raw: &[u8]) {
        let Ok(val) = minipack::decode(raw) else {
            return;
        };
        if let Some(pkts) = val.map_get("queue_packets").and_then(MpValue::as_u64) {
            self.addon_queue_packets = pkts as u32;
        }
        if let Some(bytes) = val.map_get("queue_bytes").and_then(MpValue::as_u64) {
            self.addon_queue_bytes = bytes as u32;
        }
        if let Some(drops) = val.map_get("dropped_packets").and_then(MpValue::as_u64) {
            let delta = drops.saturating_sub(self.addon_dropped_packets);
            self.window_addon_drops += delta;
            self.addon_dropped_packets = drops;
        }
        if let Some(tier) = val.map_get("data_tier").and_then(MpValue::as_str) {
            self.addon_data_tier = tier.to_string();
        }
    }

    fn compute_locked_roi(
        &self,
        backend: &mut dyn CaptureBackend,
        lock: LockedBeacon,
    ) -> Option<Region> {
        self.compute_roi_for_beacon(backend, lock, self.last_beacon.as_ref())
    }

    fn compute_roi_for_beacon(
        &self,
        backend: &mut dyn CaptureBackend,
        lock: LockedBeacon,
        beacon: Option<&ControlBeacon>,
    ) -> Option<Region> {
        let (sw, sh) = backend.screen_size().ok()?;
        let mut min_x = i64::from(lock.x);
        let mut min_y = i64::from(lock.y);
        let mut max_x = min_x + i64::from(BEACON_COLS as u32 * lock.cell_px);
        let mut max_y = min_y + i64::from(BEACON_ROWS as u32 * lock.cell_px);

        if let Some(beacon) = beacon {
            for lane in &beacon.lanes {
                let lx0 = i64::from(lock.x) + i64::from(lane.offset_x_px);
                let ly0 = i64::from(lock.y) + i64::from(lane.offset_y_px);
                let lx1 = lx0 + i64::from(lane.width_px());
                let ly1 = ly0 + i64::from(lane.height_px());
                min_x = min_x.min(lx0);
                min_y = min_y.min(ly0);
                max_x = max_x.max(lx1);
                max_y = max_y.max(ly1);
            }
        }

        let pad = 4i64;
        let x0 = (min_x - pad).clamp(0, i64::from(sw.saturating_sub(1)));
        let y0 = (min_y - pad).clamp(0, i64::from(sh.saturating_sub(1)));
        let x1 = (max_x + pad).clamp(x0 + 1, i64::from(sw));
        let y1 = (max_y + pad).clamp(y0 + 1, i64::from(sh));

        Some(Region {
            x: x0 as i32,
            y: y0 as i32,
            width: (x1 - x0) as u32,
            height: (y1 - y0) as u32,
        })
    }

    fn roll_metrics(&mut self, frame_captured: bool) {
        if frame_captured {
            self.window_frames += 1;
        }
        let elapsed = self.window_start.elapsed().as_secs_f32();
        if elapsed >= 0.5 {
            self.fps = (self.window_frames as f32) / elapsed;
            self.fast_hz = (self.window_fast_frames as f32) / elapsed;
            self.fast_kbps = (self.window_fast_bytes as f32) / 1024.0 / elapsed;
            self.data_blocks_per_sec = (self.window_data_blocks as f32) / elapsed;
            self.data_kbps = (self.window_data_bytes as f32) / 1024.0 / elapsed;
            self.aux_roi_hz = (self.window_aux_frames as f32) / elapsed;
            self.kbps = self.fast_kbps + self.data_kbps;

            let total_crc = self.window_crc_ok + self.window_crc_fail;
            if total_crc > 0 {
                self.crc_pass_rate = (self.window_crc_ok as f32) / (total_crc as f32);
            }
            self.recent_lost_blocks = self.window_lost_blocks;
            self.recent_addon_drops = self.window_addon_drops;

            self.window_start = Instant::now();
            self.window_frames = 0;
            self.window_fast_frames = 0;
            self.window_fast_bytes = 0;
            self.window_data_blocks = 0;
            self.window_data_bytes = 0;
            self.window_aux_frames = 0;
            self.window_crc_ok = 0;
            self.window_crc_fail = 0;
            self.window_lost_blocks = 0;
            self.window_addon_drops = 0;
        }
    }
}

fn lanes_fit_in_image(local_lock: LockedBeacon, beacon: &ControlBeacon, img: &RgbImage) -> bool {
    let ox = i64::from(local_lock.x);
    let oy = i64::from(local_lock.y);
    let iw = i64::from(img.width);
    let ih = i64::from(img.height);
    for lane in &beacon.lanes {
        let x0 = ox + i64::from(lane.offset_x_px);
        let y0 = oy + i64::from(lane.offset_y_px);
        let x1 = x0 + i64::from(lane.width_px());
        let y1 = y0 + i64::from(lane.height_px());
        if x0 < 0 || y0 < 0 || x1 > iw || y1 > ih {
            return false;
        }
    }
    true
}

fn extract_sub_rgb(
    img: &RgbImage,
    beacon_ox: i32,
    beacon_oy: i32,
    lane: &LaneDescriptor,
) -> Option<Vec<u8>> {
    let x0 = beacon_ox + i32::from(lane.offset_x_px);
    let y0 = beacon_oy + i32::from(lane.offset_y_px);
    let w = lane.width_px();
    let h = lane.height_px();
    if x0 < 0 || y0 < 0 || w == 0 || h == 0 {
        return None;
    }
    let x0 = x0 as u32;
    let y0 = y0 as u32;
    if x0 + w > img.width || y0 + h > img.height {
        return None;
    }
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    let src_stride = (img.width * 3) as usize;
    let row_bytes = (w * 3) as usize;
    for row in 0..h {
        let off = ((y0 + row) as usize) * src_stride + (x0 as usize) * 3;
        rgb.extend_from_slice(&img.data[off..off + row_bytes]);
    }
    Some(rgb)
}

pub fn now_unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use wb_capture::{OpticalDistortion, SyntheticCapture};
    use wb_proto::frame::{encode_data_frame, WirePacket};
    use wb_proto::optical::{render_beacon_image, render_lane_image};
    use wb_types::capture::WindowInfo;
    use wb_types::proto::{ControlFlags, Priority, QuantLevels};
    use wb_types::WbResult;

    struct TwoDisplays {
        screens: [SyntheticCapture; 2],
        selected: usize,
        search_count: usize,
        fail_roi: bool,
    }

    impl CaptureBackend for TwoDisplays {
        fn backend_name(&self) -> &'static str { "two test displays" }

        fn next_search_target(&mut self) -> WbResult<Option<WindowInfo>> {
            self.selected = self.search_count % self.screens.len();
            self.search_count += 1;
            self.window_info()
        }

        fn window_info(&mut self) -> WbResult<Option<WindowInfo>> {
            self.screens[self.selected].window_info()
        }

        fn screen_size(&mut self) -> WbResult<(u32, u32)> {
            self.screens[self.selected].screen_size()
        }

        fn grab(&mut self, region: Option<Region>) -> WbResult<RgbImage> {
            if self.fail_roi && region.is_some() {
                return Err(WbError::CaptureTransient("capture temporarily unavailable".into()));
            }
            self.screens[self.selected].grab(region)
        }
    }

    #[test]
    fn display_switch_relocks_without_restarting_the_engine() {
        let beacon = ControlBeacon {
            proto_ver: 1,
            epoch_id: 8,
            layout_gen: 1,
            ctrl_seq: 1,
            flags: ControlFlags { uplink_ready: true, ..Default::default() },
            lanes: Vec::new(),
        };
        let mut cap = TwoDisplays {
            screens: [SyntheticCapture::new(320, 200), SyntheticCapture::new(640, 360)],
            selected: 0,
            search_count: 0,
            fail_roi: false,
        };
        let mut engine = OpticalEngine::new();
        cap.screens[0].push_composited(&[(4, 4, &render_beacon_image(&beacon, 2))], Default::default());
        engine.tick(&mut cap);
        assert_eq!(engine.lock_state, LockState::Locked);

        // The old display stays online but the beacon moves to a different pixel grid.
        cap.screens[0].push_composited(&[], Default::default());
        cap.screens[1].push_composited(&[(180, 120, &render_beacon_image(&beacon, 4))], Default::default());
        for _ in 0..MAX_CONSECUTIVE_MISSES {
            engine.tick(&mut cap);
        }
        assert_eq!(engine.lock_state, LockState::Searching);
        assert!(!engine.telemetry().uplink_ready);
        engine.tick(&mut cap);
        assert_eq!(engine.lock_state, LockState::Locked);
        let lock = engine.locked_beacon.unwrap();
        assert_eq!((lock.x, lock.y, lock.cell_px), (180, 120, 4));
        engine.tick(&mut cap);
        assert_eq!(cap.search_count, 2, "stay on the locked screen for ROI reads");

        // Repeated capture errors must also let discovery run, even without a blank frame.
        cap.fail_roi = true;
        for _ in 0..MAX_CONSECUTIVE_MISSES {
            engine.tick(&mut cap);
        }
        assert_eq!(engine.lock_state, LockState::Searching);
        cap.fail_roi = false;
        engine.tick(&mut cap); // the first screen is blank
        assert_eq!(engine.lock_state, LockState::Searching);
        engine.tick(&mut cap);
        assert_eq!(engine.lock_state, LockState::Locked);

        cap.screens[0].set_window_present(false);
        cap.screens[1].set_window_present(false);
        engine.tick(&mut cap);
        assert_eq!(engine.lock_state, LockState::Idle);
        engine.tick(&mut cap);
        cap.screens[1].set_window_present(true);
        engine.tick(&mut cap);
        assert_eq!(engine.lock_state, LockState::Locked);
        assert!(engine.telemetry().last_error.is_none());
    }

    // A stream delivers a new sample only once. ROI expansion must reuse it.
    struct StreamingCapture {
        image: SyntheticCapture,
        fresh: bool,
    }

    impl CaptureBackend for StreamingCapture {
        fn backend_name(&self) -> &'static str { "test window stream" }
        fn window_info(&mut self) -> WbResult<Option<WindowInfo>> { self.image.window_info() }
        fn screen_size(&mut self) -> WbResult<(u32, u32)> { self.image.screen_size() }
        fn grab(&mut self, region: Option<Region>) -> WbResult<RgbImage> {
            if !std::mem::take(&mut self.fresh) {
                return Err(WbError::CapturePending);
            }
            self.image.grab(region)
        }
        fn regrab(&mut self, region: Option<Region>) -> WbResult<RgbImage> {
            self.image.grab(region)
        }
    }

    #[test]
    fn dynamic_data_lane_expansion_decodes_on_same_tick() {
        let mut engine = OpticalEngine::new();
        let mut cap = StreamingCapture { image: SyntheticCapture::new(640, 360), fresh: true };

        // Tick 1: Beacon only (DATA lane is OFF) -> engine locks and computes tight beacon-only ROI.
        let beacon_idle = ControlBeacon {
            proto_ver: 1,
            epoch_id: 7,
            layout_gen: 1,
            ctrl_seq: 1,
            flags: ControlFlags {
                uplink_ready: true,
                ..ControlFlags::default()
            },
            lanes: Vec::new(),
        };
        let b1 = render_beacon_image(&beacon_idle, 4);
        cap.image.push_composited(&[(4, 4, &b1)], OpticalDistortion::default());

        let out1 = engine.tick(&mut cap);
        assert_eq!(engine.lock_state, LockState::Locked);
        assert!(out1.completed.is_empty());

        // Background FPS can be much lower than the polling rate.
        for _ in 0..=MAX_CONSECUTIVE_MISSES {
            assert!(engine.tick(&mut cap).completed.is_empty());
        }
        assert_eq!(engine.lock_state, LockState::Locked);
        assert_eq!(engine.telemetry().frames_dropped, 0);
        cap.fresh = true;

        // Tick 2: DATA lane dynamically appears at M (40x10 @ 4px = 160x40px, right of beacon).
        let data_lane = LaneDescriptor {
            lane_id: 1,
            lane_type: LaneType::Data,
            levels: QuantLevels::Four,
            cell_px: 4,
            local_cal8: false,
            offset_x_px: 84,
            offset_y_px: 0,
            cols: 40,
            rows: 10,
        };
        let beacon_active = ControlBeacon {
            proto_ver: 1,
            epoch_id: 7,
            layout_gen: 2,
            ctrl_seq: 2,
            flags: ControlFlags {
                uplink_ready: true,
                ..ControlFlags::default()
            },
            lanes: vec![data_lane],
        };
        let pkt = WirePacket {
            ns_id: 1,
            kind: PacketKind::CallStreamChunk,
            priority: Priority::Normal,
            compressed: false,
            is_minipack: false,
            topic_id: 1,
            status_meta: 0,
            corr_id: 42,
            chunk_idx: 0,
            chunk_total: 1,
            payload: b"batch-0-zero-drop".to_vec(),
            msg_crc32: None,
        };
        let data_raw = encode_data_frame(2, 1, &[pkt]);
        let b2 = render_beacon_image(&beacon_active, 4);
        let d2 = render_lane_image(&data_lane, &data_raw);
        cap.image.push_composited(&[(4, 4, &b2), (88, 4, &d2)], OpticalDistortion::default());

        // Engine must re-grab the expanded ROI on THIS EXACT TICK and decode the packet immediately.
        let out2 = engine.tick(&mut cap);
        assert_eq!(out2.completed.len(), 1);
        assert_eq!(out2.completed[0].payload, b"batch-0-zero-drop");
        assert_eq!(engine.reassembler.blocks_lost_est, 0);
        assert_eq!(out2.block_loss_delta, 0);
    }
}
