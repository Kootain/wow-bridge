//! Business-agnostic in-process extension hook for `wb-daemon`.
//!
//! Higher-level executables may embed `wb-daemon` and attach a [`DaemonExtension`]
//! via [`crate::run_daemon_with_extension`] to observe decoded server messages in-process
//! (zero serialization) and serve custom `ClientMsg::Ext` channels over the same IPC port.

use wb_types::input::{KeyModifier, UplinkMode};
use wb_types::ipc::{ClientLifecycleEvent, ControlAction, QueryItemReq, ServerMsg};
use wb_types::proto::CodecKind;

/// Commands emitted by a [`DaemonExtension`] back into the `wb-daemon` runtime loop.
#[derive(Debug, Clone)]
pub enum ExtensionAction {
    /// Send `ServerMsg::ExtResp` to a specific external TCP client.
    SendExtResp {
        client_id: u64,
        client_req_id: u64,
        ok: bool,
        error_code: Option<String>,
        error: Option<String>,
        payload: Vec<u8>,
    },
    /// Send `ServerMsg::ExtEvent` to a specific external TCP client.
    SendExtEvent {
        client_id: u64,
        channel: String,
        rev: u64,
        payload: Vec<u8>,
    },
    /// Submit a local `Query` into `UplinkArbiter` as `LOCAL_EXTENSION_CLIENT_ID (0)`.
    LocalQuery {
        local_req_id: u64,
        items: Vec<QueryItemReq>,
        idle_timeout_ms: u32,
        max_retries: u8,
        retry_on_chunk_loss: bool,
        max_sack_rounds: u8,
    },
    /// Submit a local `Call` into `UplinkArbiter` as `LOCAL_EXTENSION_CLIENT_ID (0)`.
    LocalCall {
        local_req_id: u64,
        ns: String,
        method: String,
        params: Vec<u8>,
        codec: CodecKind,
        allow_hardware_click: bool,
        streaming: bool,
        idle_timeout_ms: u32,
        max_sack_rounds: u8,
    },
    /// Submit a local `PressKey` into `UplinkArbiter` as `LOCAL_EXTENSION_CLIENT_ID (0)`.
    LocalPressKey {
        local_req_id: u64,
        key: String,
        modifiers: Vec<KeyModifier>,
        hold_ms: u16,
        ttl_ms: u32,
    },
    /// Submit a local `ControlAction` (e.g., `SetInteractive` / `SetReadonly`).
    LocalControl { action: ControlAction },
}

/// Runtime context passed into every [`DaemonExtension`] callback.
pub struct ExtensionContext<'a> {
    pub uplink_mode: UplinkMode,
    pub actions: &'a mut Vec<ExtensionAction>,
}

impl<'a> ExtensionContext<'a> {
    /// Enqueue an [`ExtensionAction`] to be executed immediately after the callback returns.
    pub fn emit(&mut self, action: ExtensionAction) {
        self.actions.push(action);
    }
}

/// Business-agnostic in-process extension attached to `wb-daemon`.
///
/// All callbacks execute on the main daemon orchestration loop and MUST be non-blocking.
pub trait DaemonExtension: Send + 'static {
    /// Human-readable extension name for structured logs.
    fn name(&self) -> &'static str;

    /// Called when the optical session epoch transitions (e.g. addon `/reload`).
    fn on_epoch_changed(&mut self, _ctx: &mut ExtensionContext<'_>) {}

    /// Zero-copy in-process tap of server messages (`Manifest`, `StateFrame`, `Event`,
    /// `Stream`, `GlyphDelta`, `Status`).
    fn on_server_msg(&mut self, _msg: &ServerMsg, _ctx: &mut ExtensionContext<'_>) {}

    /// Called when an authenticated external IPC client sends `ClientMsg::Ext`.
    fn on_ext_request(
        &mut self,
        _client_id: u64,
        _client_req_id: u64,
        _channel: &str,
        _payload: &[u8],
        _ctx: &mut ExtensionContext<'_>,
    ) {
    }

    /// Called when a local RPC originated by this extension (`LocalQuery` / `LocalCall` /
    /// `LocalPressKey`) produces a response (`QueryResult` / `CallResult` / `CallProgress` /
    /// `CallStreamChunk` / `PressKeyResult`).
    fn on_local_rpc_msg(&mut self, _msg: ServerMsg, _ctx: &mut ExtensionContext<'_>) {}

    /// Called when an authenticated external IPC client connects or disconnects.
    fn on_client_lifecycle(&mut self, _ev: ClientLifecycleEvent, _ctx: &mut ExtensionContext<'_>) {}

    /// Called when `uplink_mode` changes due to an external trigger (tray, IPC `Control`,
    /// or emergency hardware Kill Switch).
    fn on_uplink_mode_changed(&mut self, _mode: UplinkMode, _ctx: &mut ExtensionContext<'_>) {}

    /// Periodic non-blocking tick synchronized with the daemon capture loop.
    fn on_tick(&mut self, _ctx: &mut ExtensionContext<'_>) {}
}
