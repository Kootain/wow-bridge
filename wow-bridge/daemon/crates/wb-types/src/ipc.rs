use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::input::{KeyModifier, UplinkMode, DEFAULT_KEY_HOLD_MS, DEFAULT_KEY_TTL_MS};
use crate::proto::{CodecKind, LaneDescriptor, ManifestApp, ResponseStatus, StreamMode};
use crate::tray::LockState;

/// Decoded state of a single business-agnostic Glyph Canvas module (`|<mod_id>|f0§f1§...§`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GlyphModuleState {
    pub complete: bool,
    pub rows: Vec<Vec<Option<String>>>,
}

pub const DEFAULT_IPC_PORT: u16 = 19730;
pub const MAX_IPC_FRAME_BYTES: usize = 16 * 1024 * 1024;
pub const DISCOVERY_ENV_VAR: &str = "WOW_BRIDGE_DISCOVERY_FILE";
/// Reserved `client_id` for an in-process `DaemonExtension` issuing local RPCs
/// (`Query` / `Call` / `PressKey` / `Control`). External TCP clients start at `1`.
pub const LOCAL_EXTENSION_CLIENT_ID: u64 = 0;

/// JSON discovery file written atomically by `wb-ipc` (`daemon.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryInfo {
    pub pid: u32,
    pub version: String,
    pub endpoint: String,
    pub token: String,
    pub started_at_unix: u64,
}

/// Single item inside a batched `ClientMsg::Query`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryItemReq {
    pub ns: String,
    pub method: String,
    #[serde(with = "serde_bytes")]
    pub params: Vec<u8>,
    pub codec: CodecKind,
}

/// Daemon control action invoked over IPC (e.g., from CLI).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlAction {
    Pause,
    Resume,
    Relocate,
    SetReadonly,
    SetInteractive,
    SyncManifest,
}

/// Messages sent from SDK clients to `wb-ipc` (tagged map with `"type"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    Hello {
        token: String,
        client_name: String,
        sdk_version: String,
        #[serde(default)]
        defer_initial_replay: bool,
    },
    Subscribe {
        #[serde(default)]
        namespaces: Vec<String>,
        #[serde(default = "default_true")]
        include_state: bool,
        #[serde(default = "default_true")]
        include_events: bool,
        #[serde(default = "default_true")]
        include_streams: bool,
        #[serde(default)]
        include_aux_roi: bool,
        #[serde(default = "default_true")]
        include_glyph: bool,
        #[serde(default = "default_true")]
        include_status: bool,
    },
    Ping {
        seq: u64,
    },
    Query {
        client_req_id: u64,
        items: Vec<QueryItemReq>,
        idle_timeout_ms: u32,
        #[serde(default)]
        max_retries: u8,
        #[serde(default)]
        retry_on_chunk_loss: bool,
        #[serde(default)]
        max_sack_rounds: u8,
    },
    Call {
        client_req_id: u64,
        ns: String,
        method: String,
        #[serde(with = "serde_bytes")]
        params: Vec<u8>,
        codec: CodecKind,
        allow_hardware_click: bool,
        streaming: bool,
        idle_timeout_ms: u32,
        #[serde(default)]
        max_sack_rounds: u8,
    },
    Control {
        action: ControlAction,
    },
    /// Physical key press into foreground WoW window (serialized with `/wb9` & clicks on UplinkWorker).
    PressKey {
        client_req_id: u64,
        key: String,
        #[serde(default)]
        modifiers: Vec<KeyModifier>,
        #[serde(default = "default_key_hold_ms")]
        hold_ms: u16,
        #[serde(default = "default_key_ttl_ms")]
        ttl_ms: u32,
    },
    /// Generic business-agnostic extension request routed to a `DaemonExtension`.
    Ext {
        client_req_id: u64,
        channel: String,
        #[serde(with = "serde_bytes")]
        payload: Vec<u8>,
    },
}

fn default_true() -> bool {
    true
}

fn default_key_hold_ms() -> u16 {
    DEFAULT_KEY_HOLD_MS
}

fn default_key_ttl_ms() -> u32 {
    DEFAULT_KEY_TTL_MS
}

/// Single decoded slot inside `ServerMsg::StateFrame`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateSlotEntry {
    pub ns: String,
    pub name: String,
    pub ns_id: u8,
    pub slot_id: u8,
    pub codec: CodecKind,
    #[serde(with = "serde_bytes")]
    pub payload: Vec<u8>,
}

/// Single query item response inside `ServerMsg::QueryResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryItemResult {
    pub ns: String,
    pub method: String,
    pub status: ResponseStatus,
    pub codec: CodecKind,
    #[serde(with = "serde_bytes")]
    pub payload: Vec<u8>,
    pub error: Option<String>,
}

/// High-level channel congestion classification computed by `wb-daemon`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CongestionLevel {
    #[default]
    None,
    Elevated,
    Congested,
}

/// Detailed optical, queue, congestion, and delay observability metrics.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelMetrics {
    pub capture_backend: String,
    // Capture & decode timings (microseconds)
    pub capture_us_avg: u32,
    pub capture_us_p95: u32,
    pub decode_us_avg: u32,

    // Per-lane rates & throughput
    pub fast_hz: f32,
    pub fast_kbps: f32,
    pub data_blocks_per_sec: f32,
    pub data_kbps: f32,
    pub aux_roi_hz: f32,

    // End-to-end / pipeline / RPC delays (milliseconds)
    pub pipeline_delay_ms_avg: f32,
    pub pipeline_delay_ms_p95: f32,
    pub state_interval_ms_avg: f32,
    pub state_interval_ms_p95: f32,
    pub uplink_inject_ms_avg: f32,
    pub rpc_rtt_ms_last: f32,
    pub rpc_rtt_ms_avg: f32,
    pub rpc_rtt_ms_p95: f32,

    // DATA lane link & reassembly health
    pub blocks_accepted: u64,
    pub blocks_duplicated: u64,
    pub blocks_lost_est: u64,
    pub reassembly_in_flight: usize,
    pub reassembly_corrupt: u64,
    pub reassembly_expired: u64,

    // Addon-side TX queue telemetry (from CTRL_HEARTBEAT)
    pub addon_queue_packets: u32,
    pub addon_queue_bytes: u32,
    pub addon_dropped_packets: u64,
    pub addon_data_tier: String,

    // Daemon-side Uplink & IPC backpressure
    pub uplink_queue_depth: usize,
    pub pending_rpc_count: usize,
    pub sack_retransmits: u64,
    pub ipc_evicted_clients: u64,

    // Universal Glyph Canvas (wb-glyph) observability
    pub glyph_available: bool,
    pub glyph_rev: u64,
    pub glyph_modules: usize,
    pub glyph_cache_hit_rate: f32,

    // Aggregated congestion verdict
    pub congestion: CongestionLevel,
    pub congestion_reasons: Vec<String>,
}

/// Status payload shared by `HelloAck` and `ServerMsg::Status`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonStatusPayload {
    pub lock_state: LockState,
    pub uplink_mode: UplinkMode,
    pub foreground_ok: bool,
    #[serde(default)]
    pub focus_on_command: bool,
    pub fps: f32,
    pub crc_pass_rate: f32,
    pub kbps: f32,
    pub frames_dropped: u64,
    pub connected_clients: usize,
    pub active_lanes: Vec<LaneDescriptor>,
    pub last_error: Option<String>,
    #[serde(default)]
    pub metrics: ChannelMetrics,
}

impl Default for DaemonStatusPayload {
    fn default() -> Self {
        Self {
            lock_state: LockState::Idle,
            uplink_mode: UplinkMode::ReadOnly,
            foreground_ok: false,
            focus_on_command: false,
            fps: 0.0,
            crc_pass_rate: 1.0,
            kbps: 0.0,
            frames_dropped: 0,
            connected_clients: 0,
            active_lanes: Vec::new(),
            last_error: None,
            metrics: ChannelMetrics::default(),
        }
    }
}

/// Messages sent from `wb-ipc` to SDK clients (tagged map with `"type"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    HelloAck {
        ok: bool,
        daemon_version: String,
        error: Option<String>,
        status: Option<DaemonStatusPayload>,
    },
    Pong {
        seq: u64,
    },
    StateFrame {
        fast_seq: u16,
        captured_at_ns: u64,
        chat_open: bool,
        cmd_box_open: bool,
        slots: Vec<StateSlotEntry>,
    },
    Event {
        ns: String,
        name: String,
        ns_id: u8,
        topic_id: u8,
        seq: u16,
        lost: u16,
        received_at_ns: u64,
        codec: CodecKind,
        #[serde(with = "serde_bytes")]
        payload: Vec<u8>,
    },
    Stream {
        ns: String,
        name: String,
        ns_id: u8,
        topic_id: u8,
        mode: StreamMode,
        seq: u16,
        chunk_count: u16,
        received_at_ns: u64,
        codec: CodecKind,
        #[serde(with = "serde_bytes")]
        payload: Vec<u8>,
    },
    AuxRoi {
        lane_id: u8,
        captured_at_ns: u64,
        width: u32,
        height: u32,
        offset_x_px: i16,
        offset_y_px: i16,
        #[serde(with = "serde_bytes")]
        rgb: Vec<u8>,
    },
    GlyphSnapshot {
        rev: u64,
        captured_at_ns: u64,
        available: bool,
        modules: BTreeMap<String, GlyphModuleState>,
    },
    GlyphDelta {
        base_rev: u64,
        rev: u64,
        captured_at_ns: u64,
        available: bool,
        updated: BTreeMap<String, GlyphModuleState>,
        removed: Vec<String>,
    },
    CallProgress {
        client_req_id: u64,
        received_chunks: u16,
        total_chunks: u16,
    },
    CallStreamChunk {
        client_req_id: u64,
        batch_seq: u16,
        is_final: bool,
        codec: CodecKind,
        #[serde(with = "serde_bytes")]
        payload: Vec<u8>,
    },
    QueryResult {
        client_req_id: u64,
        results: Vec<QueryItemResult>,
        rtt_ms: f32,
        retries: u8,
    },
    CallResult {
        client_req_id: u64,
        status: ResponseStatus,
        codec: CodecKind,
        #[serde(with = "serde_bytes")]
        payload: Vec<u8>,
        error: Option<String>,
        rtt_ms: f32,
    },
    PressKeyResult {
        client_req_id: u64,
        status: ResponseStatus,
        error: Option<String>,
        rtt_ms: f32,
    },
    Manifest {
        epoch_id: u16,
        manifest_ver: u16,
        apps: Vec<ManifestApp>,
    },
    Status(DaemonStatusPayload),
    /// Response to a client's `ClientMsg::Ext` request.
    ExtResp {
        client_req_id: u64,
        ok: bool,
        error_code: Option<String>,
        error: Option<String>,
        #[serde(with = "serde_bytes")]
        payload: Vec<u8>,
    },
    /// Server-pushed extension notification on a named channel.
    ExtEvent {
        channel: String,
        rev: u64,
        #[serde(with = "serde_bytes")]
        payload: Vec<u8>,
    },
}

/// Authenticated request forwarded from `wb-ipc` into `wb-daemon`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundClientRequest {
    pub client_id: u64,
    pub msg: ClientMsg,
}

/// Lifecycle notification emitted by `wb-ipc` when an authenticated external client
/// connects or disconnects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientLifecycleEvent {
    Connected {
        client_id: u64,
        client_name: String,
        sdk_version: String,
    },
    Disconnected {
        client_id: u64,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_msgpack_roundtrip_uses_named_tag_and_binary() {
        let msg = ServerMsg::Event {
            ns: "wow.kit".into(),
            name: "loot".into(),
            ns_id: 2,
            topic_id: 3,
            seq: 42,
            lost: 1,
            received_at_ns: 1_764_583_200_000_000_000,
            codec: CodecKind::MiniPack,
            payload: vec![0x09, 0x01, 0x06, 0x01, b'a', 0x03, 0x07],
        };
        let encoded = rmp_serde::to_vec_named(&msg).expect("encode");
        let decoded: ServerMsg = rmp_serde::from_slice(&encoded).expect("decode");
        assert_eq!(msg, decoded);

        let req = ClientMsg::Hello {
            token: "0123456789abcdef0123456789abcdef".into(),
            client_name: "test".into(),
            sdk_version: "0.1.0".into(),
            defer_initial_replay: false,
        };
        let req_bytes = rmp_serde::to_vec_named(&req).expect("encode req");
        let req_dec: ClientMsg = rmp_serde::from_slice(&req_bytes).expect("decode req");
        assert_eq!(req, req_dec);

        // Legacy Hello without `defer_initial_replay` must deserialize cleanly as false.
        let legacy_hello_json = r#"{"type":"hello","token":"abc","client_name":"old","sdk_version":"0.1.0"}"#;
        let legacy_dec: ClientMsg = serde_json::from_str(legacy_hello_json).expect("legacy hello");
        assert_eq!(
            legacy_dec,
            ClientMsg::Hello {
                token: "abc".into(),
                client_name: "old".into(),
                sdk_version: "0.1.0".into(),
                defer_initial_replay: false,
            }
        );

        // Ext / ExtResp / ExtEvent roundtrip with binary payloads.
        let ext_req = ClientMsg::Ext {
            client_req_id: 99,
            channel: "ext.echo".into(),
            payload: vec![0x81, 0xa1, b'k', 0x2a],
        };
        let ext_req_bytes = rmp_serde::to_vec_named(&ext_req).expect("encode ext_req");
        assert_eq!(
            rmp_serde::from_slice::<ClientMsg>(&ext_req_bytes).expect("decode ext_req"),
            ext_req
        );

        let ext_resp = ServerMsg::ExtResp {
            client_req_id: 99,
            ok: true,
            error_code: None,
            error: None,
            payload: vec![0xc3],
        };
        let ext_resp_bytes = rmp_serde::to_vec_named(&ext_resp).expect("encode ext_resp");
        assert_eq!(
            rmp_serde::from_slice::<ServerMsg>(&ext_resp_bytes).expect("decode ext_resp"),
            ext_resp
        );

        let ext_event = ServerMsg::ExtEvent {
            channel: "ext.delta".into(),
            rev: 7,
            payload: vec![0x90],
        };
        let ext_ev_bytes = rmp_serde::to_vec_named(&ext_event).expect("encode ext_event");
        assert_eq!(
            rmp_serde::from_slice::<ServerMsg>(&ext_ev_bytes).expect("decode ext_event"),
            ext_event
        );

        // Enforce exact IPC_SPEC.md wire strings for cross-language parity with Python SDK.
        assert_eq!(serde_json::to_string(&CodecKind::MiniPack).unwrap(), "\"minipack\"");
        assert_eq!(serde_json::to_string(&UplinkMode::ReadOnly).unwrap(), "\"readonly\"");
        assert_eq!(serde_json::to_string(&UplinkMode::Interactive).unwrap(), "\"interactive\"");
    }
}
