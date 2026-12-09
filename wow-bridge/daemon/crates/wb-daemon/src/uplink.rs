use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};
use wb_input::validate_key_press;
use wb_ipc::IpcHub;
use wb_proto::minipack::{self, MpValue};
use wb_proto::reassembly::{CompletedMessage, DataReassembler};
use wb_proto::uplink::{
    encode_call_lines, encode_query_line, encode_sack_lines, encode_sync_line,
    CALL_FLAG_HARDWARE_CLICK, CALL_FLAG_STREAMING,
};
use wb_types::input::{
    ClickTarget, KeyModifier, KeyPressSpec, UplinkMode, DEFAULT_KEY_TTL_MS, MAX_KEY_TTL_MS,
};
use wb_types::ipc::{QueryItemReq, QueryItemResult, ServerMsg};
use wb_types::proto::{CodecKind, PacketKind, ResponseStatus};
use wb_types::{WbError, WbResult};

use crate::manifest::ManifestRegistry;
use crate::metrics::RollingWindow;
use crate::uplink_worker::{JobKind, LiveUplinkGate, UplinkWorker, WorkerOutcome};

const SACK_STALL_THRESHOLD: Duration = Duration::from_millis(350);
const HARD_MAX_SACK_ROUNDS: u8 = 5;
const EARLY_RETRY_MIN_AGE: Duration = Duration::from_millis(80);

struct ActiveQuery {
    client_id: u64,
    client_req_id: u64,
    items: Vec<QueryItemReq>,
    results: Vec<Option<QueryItemResult>>,
    idle_timeout: Duration,
    max_retries: u8,
    retry_on_chunk_loss: bool,
    max_sack_rounds: u8,
    retries: u8,
    injecting: bool,
    started_at: Instant,
    sent_at: Instant,
    last_activity: Instant,
    last_progress: (u16, u16),
    last_progress_at: Instant,
    sack_rounds: u8,
}

struct ActiveCall {
    client_id: u64,
    client_req_id: u64,
    allow_hardware_click: bool,
    streaming: bool,
    idle_timeout: Duration,
    max_sack_rounds: u8,
    injecting: bool,
    started_at: Instant,
    last_activity: Instant,
    last_progress: (u16, u16),
    last_progress_at: Instant,
    sack_rounds: u8,
    click_sent: bool,
}

struct ActiveKeyPress {
    client_id: u64,
    client_req_id: u64,
    started_at: Instant,
}

/// Non-blocking Uplink Arbiter delegating all keyboard/mouse timing to [`UplinkWorker`]
/// while tracking RPC lifecycles, SACK recovery, two-stage clicks, physical key presses, and RTT metrics.
pub struct UplinkArbiter {
    worker: UplinkWorker,
    gate: Arc<LiveUplinkGate>,
    next_call_id: u16,
    next_sync_seq: u16,
    pending_queries: HashMap<u16, ActiveQuery>,
    pending_calls: HashMap<u16, ActiveCall>,
    pending_keys: HashMap<u16, ActiveKeyPress>,
    sack_stall_threshold: Duration,

    // Observability metrics
    inject_ms_win: RollingWindow,
    rpc_rtt_ms_win: RollingWindow,
    sack_retransmits: u64,
}

impl UplinkArbiter {
    pub fn new(worker: UplinkWorker, gate: Arc<LiveUplinkGate>) -> Self {
        Self {
            worker,
            gate,
            next_call_id: 1,
            next_sync_seq: 1,
            pending_queries: HashMap::new(),
            pending_calls: HashMap::new(),
            pending_keys: HashMap::new(),
            sack_stall_threshold: SACK_STALL_THRESHOLD,
            inject_ms_win: RollingWindow::new(64),
            rpc_rtt_ms_win: RollingWindow::new(64),
            sack_retransmits: 0,
        }
    }

    pub fn pending_rpc_count(&self) -> usize {
        self.pending_queries.len() + self.pending_calls.len()
    }

    pub fn uplink_queue_depth(&self) -> usize {
        self.gate.queue_depth()
    }

    pub fn sack_retransmits(&self) -> u64 {
        self.sack_retransmits
    }

    pub fn inject_ms_avg(&self) -> f32 {
        self.inject_ms_win.avg()
    }

    pub fn rpc_rtt_stats(&self) -> (f32, f32, f32) {
        (
            self.rpc_rtt_ms_win.last(),
            self.rpc_rtt_ms_win.avg(),
            self.rpc_rtt_ms_win.p95(),
        )
    }

    fn alloc_call_id(&mut self) -> u16 {
        for _ in 0..65535 {
            let id = self.next_call_id;
            self.next_call_id = if self.next_call_id == u16::MAX {
                1
            } else {
                self.next_call_id + 1
            };
            if !self.pending_queries.contains_key(&id)
                && !self.pending_calls.contains_key(&id)
                && !self.pending_keys.contains_key(&id)
            {
                return id;
            }
        }
        1
    }

    pub fn is_kill_switch_pressed(&self) -> bool {
        self.gate.is_kill_switch_pressed()
    }

    pub fn release_all(&self) {
        self.worker.release_all();
    }

    pub fn shutdown(&mut self) {
        self.worker.shutdown();
    }

    /// Enqueue `/wb9 sync <seq> #<crc>` on the worker when in Interactive mode.
    pub fn request_sync_manifest(&mut self, incoming_command: bool) -> WbResult<()> {
        let may_focus = incoming_command && self.gate.may_request_focus();
        if !may_focus && !self.gate.check_ready_for_typing(true) {
            return Err(WbError::UplinkDisabled);
        }
        let seq = self.next_sync_seq;
        self.next_sync_seq = self.next_sync_seq.wrapping_add(1).max(1);
        let line = encode_sync_line(seq)?;
        self.worker
            .enqueue_lines(0, JobKind::SyncManifest, vec![line], incoming_command)
    }

    /// Handle `ClientMsg::Query` without blocking the optical capture loop.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_query(
        &mut self,
        client_id: u64,
        client_req_id: u64,
        items: Vec<QueryItemReq>,
        idle_timeout_ms: u32,
        max_retries: u8,
        retry_on_chunk_loss: bool,
        max_sack_rounds: u8,
        hub: &IpcHub,
    ) {
        if items.is_empty() {
            hub.send_to_client(
                client_id,
                ServerMsg::QueryResult {
                    client_req_id,
                    results: Vec::new(),
                    rtt_ms: 0.0,
                    retries: 0,
                },
            );
            return;
        }

        if self.gate.mode() != UplinkMode::Interactive {
            emit_query_error(
                client_id,
                client_req_id,
                items,
                ResponseStatus::UplinkDisabled,
                "daemon is in ReadOnly mode",
                0,
                0.0,
                hub,
            );
            return;
        }

        let mut seen = HashSet::new();
        if items
            .iter()
            .any(|it| !seen.insert((it.ns.clone(), it.method.clone())))
        {
            emit_query_error(
                client_id,
                client_req_id,
                items,
                ResponseStatus::BadParams,
                "duplicate (ns, method) in single query batch",
                0,
                0.0,
                hub,
            );
            return;
        }

        let call_id = self.alloc_call_id();
        let wire_items: Vec<(&str, &str, &[u8])> = items
            .iter()
            .map(|it| (it.ns.as_str(), it.method.as_str(), it.params.as_slice()))
            .collect();
        let line = match encode_query_line(call_id, &wire_items) {
            Ok(l) => l,
            Err(e) => {
                emit_query_error(
                    client_id,
                    client_req_id,
                    items,
                    ResponseStatus::BadParams,
                    &e.to_string(),
                    0,
                    0.0,
                    hub,
                );
                return;
            }
        };

        let items_desc: Vec<String> = items
            .iter()
            .map(|it| format!("{}:{}", it.ns, it.method))
            .collect();
        if let Err(e) = self
            .worker
            .enqueue_lines(call_id, JobKind::Query, vec![line], true)
        {
            emit_query_error(
                client_id,
                client_req_id,
                items,
                error_to_status(&e),
                &e.to_string(),
                0,
                0.0,
                hub,
            );
            return;
        }
        info!(
            call_id,
            client_id,
            client_req_id,
            items = %items_desc.join(","),
            "enqueued uplink /wb9 q"
        );

        let now = Instant::now();
        let count = items.len();
        self.pending_queries.insert(
            call_id,
            ActiveQuery {
                client_id,
                client_req_id,
                items,
                results: vec![None; count],
                idle_timeout: Duration::from_millis(u64::from(idle_timeout_ms.max(200))),
                max_retries,
                retry_on_chunk_loss,
                max_sack_rounds: max_sack_rounds.min(HARD_MAX_SACK_ROUNDS),
                retries: 0,
                injecting: true,
                started_at: now,
                sent_at: now,
                last_activity: now,
                last_progress: (0, 0),
                last_progress_at: now,
                sack_rounds: 0,
            },
        );
    }

    /// Handle `ClientMsg::Call` without blocking the optical capture loop.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_call(
        &mut self,
        client_id: u64,
        client_req_id: u64,
        ns: String,
        method: String,
        params: Vec<u8>,
        allow_hardware_click: bool,
        streaming: bool,
        idle_timeout_ms: u32,
        max_sack_rounds: u8,
        hub: &IpcHub,
    ) {
        if self.gate.mode() != UplinkMode::Interactive {
            hub.send_to_client(
                client_id,
                ServerMsg::CallResult {
                    client_req_id,
                    status: ResponseStatus::UplinkDisabled,
                    codec: CodecKind::Raw,
                    payload: Vec::new(),
                    error: Some("daemon is in ReadOnly mode".into()),
                    rtt_ms: 0.0,
                },
            );
            return;
        }

        let call_id = self.alloc_call_id();
        let mut flags = 0u8;
        if allow_hardware_click {
            flags |= CALL_FLAG_HARDWARE_CLICK;
        }
        if streaming {
            flags |= CALL_FLAG_STREAMING;
        }

        let lines = match encode_call_lines(call_id, &ns, &method, flags, &params) {
            Ok(l) => l,
            Err(e) => {
                hub.send_to_client(
                    client_id,
                    ServerMsg::CallResult {
                        client_req_id,
                        status: ResponseStatus::BadParams,
                        codec: CodecKind::Raw,
                        payload: Vec::new(),
                        error: Some(e.to_string()),
                        rtt_ms: 0.0,
                    },
                );
                return;
            }
        };

        if let Err(e) = self
            .worker
            .enqueue_lines(call_id, JobKind::Call, lines, true)
        {
            hub.send_to_client(
                client_id,
                ServerMsg::CallResult {
                    client_req_id,
                    status: error_to_status(&e),
                    codec: CodecKind::Raw,
                    payload: Vec::new(),
                    error: Some(e.to_string()),
                    rtt_ms: 0.0,
                },
            );
            return;
        }
        info!(
            call_id,
            client_id,
            client_req_id,
            ns = %ns,
            method = %method,
            streaming,
            allow_hardware_click,
            "enqueued uplink /wb9 c"
        );

        let now = Instant::now();
        self.pending_calls.insert(
            call_id,
            ActiveCall {
                client_id,
                client_req_id,
                allow_hardware_click,
                streaming,
                idle_timeout: Duration::from_millis(u64::from(idle_timeout_ms.max(250))),
                max_sack_rounds: max_sack_rounds.min(HARD_MAX_SACK_ROUNDS),
                injecting: true,
                started_at: now,
                last_activity: now,
                last_progress: (0, 0),
                last_progress_at: now,
                sack_rounds: 0,
                click_sent: false,
            },
        );
    }

    /// Handle `ClientMsg::PressKey`: validate against allowlist & safety gate, then execute
    /// serialized on `UplinkWorker` (mutually exclusive with `/wb9` chat commands and clicks).
    #[allow(clippy::too_many_arguments)]
    pub fn handle_press_key(
        &mut self,
        client_id: u64,
        client_req_id: u64,
        key: String,
        modifiers: Vec<KeyModifier>,
        hold_ms: u16,
        ttl_ms: u32,
        hub: &IpcHub,
    ) {
        let spec = KeyPressSpec {
            key,
            modifiers,
            hold_ms,
        };
        if let Err(e) = validate_key_press(&spec) {
            hub.send_to_client(
                client_id,
                ServerMsg::PressKeyResult {
                    client_req_id,
                    status: ResponseStatus::BadParams,
                    error: Some(e.to_string()),
                    rtt_ms: 0.0,
                },
            );
            return;
        }
        if ttl_ms > MAX_KEY_TTL_MS {
            hub.send_to_client(
                client_id,
                ServerMsg::PressKeyResult {
                    client_req_id,
                    status: ResponseStatus::BadParams,
                    error: Some(format!(
                        "ttl_ms {ttl_ms} exceeds maximum {MAX_KEY_TTL_MS}ms"
                    )),
                    rtt_ms: 0.0,
                },
            );
            return;
        }
        if let Err((status, reason)) = self.gate.check_key_admission() {
            hub.send_to_client(
                client_id,
                ServerMsg::PressKeyResult {
                    client_req_id,
                    status,
                    error: Some(reason.into()),
                    rtt_ms: 0.0,
                },
            );
            return;
        }

        let eff_ttl = if ttl_ms == 0 {
            DEFAULT_KEY_TTL_MS
        } else {
            ttl_ms
        };
        let now = Instant::now();
        let deadline = now + Duration::from_millis(u64::from(eff_ttl));
        let call_id = self.alloc_call_id();

        if let Err(e) = self.worker.enqueue_key(call_id, spec, deadline) {
            hub.send_to_client(
                client_id,
                ServerMsg::PressKeyResult {
                    client_req_id,
                    status: error_to_status(&e),
                    error: Some(e.to_string()),
                    rtt_ms: 0.0,
                },
            );
            return;
        }

        self.pending_keys.insert(
            call_id,
            ActiveKeyPress {
                client_id,
                client_req_id,
                started_at: now,
            },
        );
    }

    /// Process an asynchronous completion outcome returned by [`UplinkWorker`].
    pub fn on_worker_outcome(&mut self, outcome: WorkerOutcome, hub: &IpcHub) {
        self.inject_ms_win.push(outcome.inject_ms);
        let now = Instant::now();

        match outcome.kind {
            JobKind::Query => match outcome.result {
                Ok(()) => {
                    if let Some(q) = self.pending_queries.get_mut(&outcome.call_id) {
                        q.injecting = false;
                        q.sent_at = now;
                        q.last_activity = now;
                        q.last_progress_at = now;
                    }
                }
                Err(e) => {
                    if let Some(q) = self.pending_queries.remove(&outcome.call_id) {
                        let rtt_ms = q.started_at.elapsed().as_secs_f32() * 1000.0;
                        emit_query_error(
                            q.client_id,
                            q.client_req_id,
                            q.items,
                            error_to_status(&e),
                            &e.to_string(),
                            q.retries,
                            rtt_ms,
                            hub,
                        );
                    }
                }
            },
            JobKind::Call => match outcome.result {
                Ok(()) => {
                    if let Some(c) = self.pending_calls.get_mut(&outcome.call_id) {
                        c.injecting = false;
                        c.last_activity = now;
                        c.last_progress_at = now;
                    }
                }
                Err(e) => {
                    if let Some(c) = self.pending_calls.remove(&outcome.call_id) {
                        hub.send_to_client(
                            c.client_id,
                            ServerMsg::CallResult {
                                client_req_id: c.client_req_id,
                                status: error_to_status(&e),
                                codec: CodecKind::Raw,
                                payload: Vec::new(),
                                error: Some(e.to_string()),
                                rtt_ms: c.started_at.elapsed().as_secs_f32() * 1000.0,
                            },
                        );
                    }
                }
            },
            JobKind::HardwareClick => match outcome.result {
                Ok(()) => {
                    if let Some(c) = self.pending_calls.get_mut(&outcome.call_id) {
                        c.injecting = false;
                        c.last_activity = now;
                    }
                }
                Err(e) => {
                    if let Some(c) = self.pending_calls.remove(&outcome.call_id) {
                        hub.send_to_client(
                            c.client_id,
                            ServerMsg::CallResult {
                                client_req_id: c.client_req_id,
                                status: error_to_status(&e),
                                codec: CodecKind::Raw,
                                payload: Vec::new(),
                                error: Some(format!("hardware click failed: {e}")),
                                rtt_ms: c.started_at.elapsed().as_secs_f32() * 1000.0,
                            },
                        );
                    }
                }
            },
            JobKind::Sack => {
                if let Err(e) = outcome.result {
                    debug!(call_id = outcome.call_id, error = %e, "SACK /wb9 r worker aborted");
                }
            }
            JobKind::SyncManifest => {
                if let Err(e) = outcome.result {
                    debug!(error = %e, "sync manifest worker aborted");
                }
            }
            JobKind::KeyPress => {
                if let Some(kp) = self.pending_keys.remove(&outcome.call_id) {
                    let rtt_ms = kp.started_at.elapsed().as_secs_f32() * 1000.0;
                    let (status, error) = match outcome.result {
                        Ok(()) => (ResponseStatus::Ok, None),
                        Err(e) => (
                            outcome.status_override.unwrap_or_else(|| error_to_status(&e)),
                            Some(e.to_string()),
                        ),
                    };
                    hub.send_to_client(
                        kp.client_id,
                        ServerMsg::PressKeyResult {
                            client_req_id: kp.client_req_id,
                            status,
                            error,
                            rtt_ms,
                        },
                    );
                }
            }
        }
    }

    /// Process a completed optical `DATA` message. Returns `true` if consumed as RPC output.
    pub fn on_completed_message(
        &mut self,
        msg: &CompletedMessage,
        manifest: &ManifestRegistry,
        hub: &IpcHub,
    ) -> bool {
        match msg.kind {
            PacketKind::Response => {
                if self.handle_query_response(msg, manifest, hub) {
                    return true;
                }
                if self.handle_call_response(msg, hub) {
                    return true;
                }
                false
            }
            PacketKind::CallStreamChunk => self.handle_stream_chunk(msg, hub),
            _ => false,
        }
    }

    fn handle_query_response(
        &mut self,
        msg: &CompletedMessage,
        manifest: &ManifestRegistry,
        hub: &IpcHub,
    ) -> bool {
        let Some(q) = self.pending_queries.get_mut(&msg.corr_id) else {
            return false;
        };

        let status = ResponseStatus::from_wire_u8(msg.status_meta).unwrap_or(ResponseStatus::Failed);
        let error = if status == ResponseStatus::Ok {
            None
        } else {
            extract_error_string(&msg.payload, msg.codec)
        };

        let resolved_ns = manifest.ns_name(msg.ns_id);
        let resolved_method = manifest.query_name(msg.ns_id, msg.topic_id);

        let slot_idx = if let Some(ref m) = resolved_method {
            q.items
                .iter()
                .enumerate()
                .find(|(idx, it)| {
                    q.results[*idx].is_none() && it.ns == resolved_ns && &it.method == m
                })
                .map(|(idx, _)| idx)
        } else {
            None
        }
        .or_else(|| q.results.iter().position(Option::is_none));

        if let Some(idx) = slot_idx {
            let item = &q.items[idx];
            q.results[idx] = Some(QueryItemResult {
                ns: item.ns.clone(),
                method: item.method.clone(),
                status,
                codec: msg.codec,
                payload: msg.payload.clone(),
                error,
            });
            q.last_activity = Instant::now();
        }

        if q.results.iter().all(Option::is_some) {
            let q = self.pending_queries.remove(&msg.corr_id).unwrap();
            let rtt_ms = q.started_at.elapsed().as_secs_f32() * 1000.0;
            self.rpc_rtt_ms_win.push(rtt_ms);
            let results = q.results.into_iter().flatten().collect();
            hub.send_to_client(
                q.client_id,
                ServerMsg::QueryResult {
                    client_req_id: q.client_req_id,
                    results,
                    rtt_ms,
                    retries: q.retries,
                },
            );
        }

        true
    }

    fn handle_call_response(&mut self, msg: &CompletedMessage, hub: &IpcHub) -> bool {
        let Some(call_snapshot) = self.pending_calls.get(&msg.corr_id).map(|c| {
            (
                c.client_id,
                c.client_req_id,
                c.allow_hardware_click,
                c.click_sent,
            )
        }) else {
            return false;
        };

        let status = ResponseStatus::from_wire_u8(msg.status_meta).unwrap_or(ResponseStatus::Failed);

        if status == ResponseStatus::PendingClick {
            let (client_id, client_req_id, allow_click, click_sent) = call_snapshot;
            if click_sent {
                return true;
            }
            if !allow_click {
                let call = self.pending_calls.remove(&msg.corr_id).unwrap();
                hub.send_to_client(
                    client_id,
                    ServerMsg::CallResult {
                        client_req_id,
                        status: ResponseStatus::Rejected,
                        codec: CodecKind::Raw,
                        payload: Vec::new(),
                        error: Some("hardware click not authorized".into()),
                        rtt_ms: call.started_at.elapsed().as_secs_f32() * 1000.0,
                    },
                );
                return true;
            }

            let click_info = parse_pending_click_payload(&msg.payload);
            match (click_info, self.gate.client_rect()) {
                (Ok((x_ratio, y_ratio, ttl_ms)), Some(client_rect))
                    if self.gate.check_ready_for_click() =>
                {
                    info!(
                        call_id = msg.corr_id,
                        x_ratio,
                        y_ratio,
                        ttl_ms,
                        "scheduling two-stage hardware click on uplink worker"
                    );
                    let target = ClickTarget {
                        x_ratio,
                        y_ratio,
                        expected_client_rect: client_rect,
                    };
                    if let Err(e) = self.worker.enqueue_click(msg.corr_id, target) {
                        let call = self.pending_calls.remove(&msg.corr_id).unwrap();
                        hub.send_to_client(
                            client_id,
                            ServerMsg::CallResult {
                                client_req_id,
                                status: error_to_status(&e),
                                codec: CodecKind::Raw,
                                payload: Vec::new(),
                                error: Some(format!("hardware click enqueue failed: {e}")),
                                rtt_ms: call.started_at.elapsed().as_secs_f32() * 1000.0,
                            },
                        );
                    } else if let Some(call) = self.pending_calls.get_mut(&msg.corr_id) {
                        call.click_sent = true;
                        call.injecting = true;
                        call.last_activity = Instant::now();
                        call.idle_timeout = call
                            .idle_timeout
                            .max(Duration::from_millis(ttl_ms.max(2000)));
                    }
                }
                (Err(e), _) => {
                    let call = self.pending_calls.remove(&msg.corr_id).unwrap();
                    hub.send_to_client(
                        client_id,
                        ServerMsg::CallResult {
                            client_req_id,
                            status: ResponseStatus::Failed,
                            codec: CodecKind::Raw,
                            payload: Vec::new(),
                            error: Some(format!("invalid PendingClick payload: {e}")),
                            rtt_ms: call.started_at.elapsed().as_secs_f32() * 1000.0,
                        },
                    );
                }
                (_, _) => {
                    let call = self.pending_calls.remove(&msg.corr_id).unwrap();
                    hub.send_to_client(
                        client_id,
                        ServerMsg::CallResult {
                            client_req_id,
                            status: ResponseStatus::Rejected,
                            codec: CodecKind::Raw,
                            payload: Vec::new(),
                            error: Some(
                                "cannot execute hardware click: WoW window not ready/foreground"
                                    .into(),
                            ),
                            rtt_ms: call.started_at.elapsed().as_secs_f32() * 1000.0,
                        },
                    );
                }
            }
            return true;
        }

        let call = self.pending_calls.remove(&msg.corr_id).unwrap();
        let rtt_ms = call.started_at.elapsed().as_secs_f32() * 1000.0;
        self.rpc_rtt_ms_win.push(rtt_ms);
        let error = if status == ResponseStatus::Ok || status == ResponseStatus::StreamFinal {
            None
        } else {
            extract_error_string(&msg.payload, msg.codec)
        };
        hub.send_to_client(
            call.client_id,
            ServerMsg::CallResult {
                client_req_id: call.client_req_id,
                status,
                codec: msg.codec,
                payload: msg.payload.clone(),
                error,
                rtt_ms,
            },
        );
        true
    }

    fn handle_stream_chunk(&mut self, msg: &CompletedMessage, hub: &IpcHub) -> bool {
        let Some(call) = self.pending_calls.get_mut(&msg.corr_id) else {
            return false;
        };
        if !call.streaming || msg.payload.len() < 2 {
            return false;
        }
        let batch_seq = u16::from_be_bytes([msg.payload[0], msg.payload[1]]);
        let body = msg.payload[2..].to_vec();
        let is_final = ResponseStatus::from_wire_u8(msg.status_meta)
            == Some(ResponseStatus::StreamFinal);

        call.last_activity = Instant::now();
        let client_id = call.client_id;
        let client_req_id = call.client_req_id;
        let started_at = call.started_at;

        hub.send_to_client(
            client_id,
            ServerMsg::CallStreamChunk {
                client_req_id,
                batch_seq,
                is_final,
                codec: msg.codec,
                payload: body,
            },
        );

        if is_final {
            self.rpc_rtt_ms_win
                .push(started_at.elapsed().as_secs_f32() * 1000.0);
            self.pending_calls.remove(&msg.corr_id);
        }
        true
    }

    /// Periodic non-blocking maintenance: push `CallProgress`, schedule SACK `/wb9 r`,
    /// perform `Query` early retries on `pkt_block_seq` loss, and enforce idle timeouts.
    pub fn on_tick(
        &mut self,
        progress: &[(u16, u16, u16)],
        block_loss_delta: u64,
        reassembler: &DataReassembler,
        hub: &IpcHub,
    ) {
        let now = Instant::now();

        // 1. Push CallProgress and refresh idle timers whenever chunks arrive.
        for &(call_id, received, total) in progress {
            if let Some(q) = self.pending_queries.get_mut(&call_id) {
                if (received, total) != q.last_progress {
                    q.last_progress = (received, total);
                    q.last_progress_at = now;
                    q.last_activity = now;
                    hub.send_to_client(
                        q.client_id,
                        ServerMsg::CallProgress {
                            client_req_id: q.client_req_id,
                            received_chunks: received,
                            total_chunks: total,
                        },
                    );
                }
            } else if let Some(c) = self.pending_calls.get_mut(&call_id) {
                if (received, total) != c.last_progress {
                    c.last_progress = (received, total);
                    c.last_progress_at = now;
                    c.last_activity = now;
                    hub.send_to_client(
                        c.client_id,
                        ServerMsg::CallProgress {
                            client_req_id: c.client_req_id,
                            received_chunks: received,
                            total_chunks: total,
                        },
                    );
                }
            }
        }

        // 2. Opt-in SACK selective retransmit (`/wb9 r`) for stalled multi-chunk responses.
        //    Disabled by default (`max_sack_rounds == 0`) to avoid unprompted uplink chat injection.
        let mut sack_targets = Vec::new();
        for (&call_id, q) in &self.pending_queries {
            let (rec, tot) = q.last_progress;
            if !q.injecting
                && rec > 0
                && rec < tot
                && q.sack_rounds < q.max_sack_rounds
                && now.duration_since(q.last_progress_at) >= self.sack_stall_threshold
            {
                sack_targets.push((call_id, true));
            }
        }
        for (&call_id, c) in &self.pending_calls {
            let (rec, tot) = c.last_progress;
            if !c.injecting
                && rec > 0
                && rec < tot
                && c.sack_rounds < c.max_sack_rounds
                && now.duration_since(c.last_progress_at) >= self.sack_stall_threshold
            {
                sack_targets.push((call_id, false));
            }
        }
        for (call_id, is_query) in sack_targets {
            let missing = reassembler.missing_response_chunks(call_id);
            if missing.is_empty() || !self.gate.check_ready_for_typing(true) {
                continue;
            }
            if let Ok(lines) = encode_sack_lines(call_id, &missing) {
                if self
                    .worker
                    .enqueue_lines(call_id, JobKind::Sack, lines, false)
                    .is_ok()
                {
                    self.sack_retransmits += 1;
                    info!(
                        call_id,
                        missing_count = missing.len(),
                        "scheduled SACK /wb9 r selective retransmit"
                    );
                    if is_query {
                        if let Some(q) = self.pending_queries.get_mut(&call_id) {
                            q.sack_rounds += 1;
                            q.last_progress_at = now;
                            q.last_activity = now;
                        }
                    } else if let Some(c) = self.pending_calls.get_mut(&call_id) {
                        c.sack_rounds += 1;
                        c.last_progress_at = now;
                        c.last_activity = now;
                    }
                }
            }
        }

        // 3. Early retry on pkt_block_seq loss + idle timeout handling for Queries.
        let query_ids: Vec<u16> = self.pending_queries.keys().copied().collect();
        for old_call_id in query_ids {
            let Some(q) = self.pending_queries.get(&old_call_id) else {
                continue;
            };
            if q.injecting {
                continue;
            }
            let timed_out = now.duration_since(q.last_activity) >= q.idle_timeout;
            let early_loss_retry = block_loss_delta > 0
                && q.retry_on_chunk_loss
                && q.last_progress.0 == 0
                && q.results.iter().all(Option::is_none)
                && now.duration_since(q.sent_at) >= EARLY_RETRY_MIN_AGE;

            if !timed_out && !early_loss_retry {
                continue;
            }

            if q.retries < q.max_retries && self.gate.check_ready_for_typing(true) {
                let mut q = self.pending_queries.remove(&old_call_id).unwrap();
                let new_call_id = self.alloc_call_id();
                let wire_items: Vec<(&str, &str, &[u8])> = q
                    .items
                    .iter()
                    .map(|it| (it.ns.as_str(), it.method.as_str(), it.params.as_slice()))
                    .collect();
                if let Ok(line) = encode_query_line(new_call_id, &wire_items) {
                    if self
                        .worker
                        .enqueue_lines(new_call_id, JobKind::Query, vec![line], false)
                        .is_ok()
                    {
                        q.retries += 1;
                        q.injecting = true;
                        q.sent_at = now;
                        q.last_activity = now;
                        q.last_progress = (0, 0);
                        q.last_progress_at = now;
                        q.sack_rounds = 0;
                        info!(
                            old_call_id,
                            new_call_id,
                            retry = q.retries,
                            early_loss = early_loss_retry,
                            "scheduled read-only query retry"
                        );
                        self.pending_queries.insert(new_call_id, q);
                        continue;
                    }
                }
                emit_query_timeout(q, hub);
            } else if timed_out {
                let q = self.pending_queries.remove(&old_call_id).unwrap();
                emit_query_timeout(q, hub);
            }
        }

        // 4. Idle timeout sweep for Calls (NEVER auto-retry side-effecting calls!).
        let expired_calls: Vec<u16> = self
            .pending_calls
            .iter()
            .filter(|(_, c)| !c.injecting && now.duration_since(c.last_activity) >= c.idle_timeout)
            .map(|(&id, _)| id)
            .collect();
        for call_id in expired_calls {
            if let Some(c) = self.pending_calls.remove(&call_id) {
                warn!(
                    call_id,
                    client_req_id = c.client_req_id,
                    "call idle timeout (returning TimeoutUncertain without retry)"
                );
                hub.send_to_client(
                    c.client_id,
                    ServerMsg::CallResult {
                        client_req_id: c.client_req_id,
                        status: ResponseStatus::TimeoutUncertain,
                        codec: CodecKind::Raw,
                        payload: Vec::new(),
                        error: Some("call idle timeout (no automatic retry)".into()),
                        rtt_ms: c.started_at.elapsed().as_secs_f32() * 1000.0,
                    },
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_query_error(
    client_id: u64,
    client_req_id: u64,
    items: Vec<QueryItemReq>,
    status: ResponseStatus,
    message: &str,
    retries: u8,
    rtt_ms: f32,
    hub: &IpcHub,
) {
    let results = items
        .into_iter()
        .map(|it| QueryItemResult {
            ns: it.ns,
            method: it.method,
            status,
            codec: CodecKind::Raw,
            payload: Vec::new(),
            error: Some(message.to_string()),
        })
        .collect();
    hub.send_to_client(
        client_id,
        ServerMsg::QueryResult {
            client_req_id,
            results,
            rtt_ms,
            retries,
        },
    );
}

fn emit_query_timeout(q: ActiveQuery, hub: &IpcHub) {
    let results = q
        .items
        .into_iter()
        .zip(q.results)
        .map(|(it, maybe)| {
            maybe.unwrap_or(QueryItemResult {
                ns: it.ns,
                method: it.method,
                status: ResponseStatus::TimeoutUncertain,
                codec: CodecKind::Raw,
                payload: Vec::new(),
                error: Some("query timed out".into()),
            })
        })
        .collect();
    hub.send_to_client(
        q.client_id,
        ServerMsg::QueryResult {
            client_req_id: q.client_req_id,
            results,
            rtt_ms: q.started_at.elapsed().as_secs_f32() * 1000.0,
            retries: q.retries,
        },
    );
}

fn error_to_status(e: &WbError) -> ResponseStatus {
    match e {
        WbError::UplinkDisabled => ResponseStatus::UplinkDisabled,
        WbError::InvalidUplinkLine(_) => ResponseStatus::BadParams,
        WbError::PermissionDenied(_) => ResponseStatus::Rejected,
        _ => ResponseStatus::Failed,
    }
}

fn extract_error_string(payload: &[u8], codec: CodecKind) -> Option<String> {
    if payload.is_empty() {
        return None;
    }
    if codec == CodecKind::MiniPack {
        if let Ok(val) = minipack::decode(payload) {
            if let Some(s) = val.map_get("error").and_then(MpValue::as_str) {
                return Some(s.to_string());
            }
        }
    }
    std::str::from_utf8(payload).ok().map(ToString::to_string)
}

fn parse_pending_click_payload(payload: &[u8]) -> WbResult<(f32, f32, u64)> {
    let val = minipack::decode(payload)?;
    let x = val
        .map_get("x")
        .and_then(MpValue::as_u64)
        .ok_or_else(|| WbError::Protocol("PendingClick missing 'x'".into()))?;
    let y = val
        .map_get("y")
        .and_then(MpValue::as_u64)
        .ok_or_else(|| WbError::Protocol("PendingClick missing 'y'".into()))?;
    let ttl_ms = val
        .map_get("ttl_ms")
        .and_then(MpValue::as_u64)
        .unwrap_or(12_000);
    Ok(((x as f32) / 10_000.0, (y as f32) / 10_000.0, ttl_ms))
}
