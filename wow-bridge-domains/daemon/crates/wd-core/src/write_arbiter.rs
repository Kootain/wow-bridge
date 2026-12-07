//! Global FIFO write-lock arbiter and Interactive mode reference counter.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use serde_json::Value;
use wb_daemon::ExtensionAction;
use wb_proto::minipack;
use wb_types::input::UplinkMode;
use wb_types::ipc::ControlAction;
use wb_types::proto::{CodecKind, ResponseStatus};
use wd_types::{DomainActionResponse, DomainErrorCode, WriteLockStatus};

use crate::decoder::mp_to_json;

/// Request queued for execution under the global FIFO write lock.
#[derive(Debug, Clone)]
pub struct WriteRequest {
    pub client_id: u64,
    pub client_req_id: u64,
    pub client_name: String,
    pub domain: String,
    pub capability: String,
    pub method: String,
    pub params_minipack: Vec<u8>,
    pub auto_interactive: bool,
    pub allow_hardware_click: bool,
    pub timeout_ms: u32,
    pub lock_timeout: Duration,
    pub enqueued_at: Instant,
    /// Internal daemon-initiated call (e.g. `auto_stop_on_disconnect`), no `ExtResp` emitted.
    pub internal_only: bool,
}

#[derive(Debug, Clone)]
struct ActiveWrite {
    local_req_id: u64,
    req: WriteRequest,
    holds_interactive_ref: bool,
    started_at: Instant,
    client_disconnected: bool,
}

/// Outcome returned when a write call finishes so callers can trigger targeted cache invalidation.
#[derive(Debug, Clone)]
pub struct CompletedWriteInfo {
    pub domain: String,
    pub method: String,
    pub ok: bool,
}

/// Serializes all domain write actions across external clients and safely manages
/// `ReadOnly <-> Interactive` reference-counted elevation.
#[derive(Debug, Default)]
pub struct WriteArbiter {
    active: Option<ActiveWrite>,
    queue: VecDeque<WriteRequest>,
    /// Per-client long-lived interactive leases granted via `domain.session`.
    client_leases: HashMap<u64, u32>,
    /// Total active interactive references (session leases + active write auto_interactive).
    interactive_refs: u32,
    /// True only when this arbiter itself elevated `ReadOnly -> Interactive`.
    /// Prevents downgrading a user who manually enabled Interactive in the tray!
    elevated_from_readonly: bool,
}

impl WriteArbiter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn interactive_refs(&self) -> u32 {
        self.interactive_refs
    }

    pub fn client_lease_count(&self, client_id: u64) -> u32 {
        self.client_leases.get(&client_id).copied().unwrap_or(0)
    }

    pub fn status(&self) -> WriteLockStatus {
        WriteLockStatus {
            holder_client_id: self.active.as_ref().map(|a| a.req.client_id),
            holder_name: self.active.as_ref().map(|a| a.req.client_name.clone()),
            holder_method: self
                .active
                .as_ref()
                .map(|a| format!("{}.{}", a.req.domain, a.req.method)),
            queue_len: self.queue.len(),
            interactive_refs: self.interactive_refs,
        }
    }

    pub fn is_active_req(&self, local_req_id: u64) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| a.local_req_id == local_req_id)
    }

    /// True when a slow `/wb9` write call is currently in flight.
    pub fn is_busy(&self) -> bool {
        self.active.is_some()
    }

    /// Acquire an internal Interactive ref (e.g. for `domain.get` with `auto_interactive=true`).
    pub fn acquire_internal_ref(
        &mut self,
        current_mode: UplinkMode,
        actions: &mut Vec<ExtensionAction>,
    ) {
        self.inc_interactive_ref(current_mode, actions);
    }

    /// Release an internal Interactive ref.
    pub fn release_internal_ref(&mut self, actions: &mut Vec<ExtensionAction>) {
        self.dec_interactive_ref(actions);
    }

    /// Grant a session-scoped Interactive lease (`domain.session(acquire_interactive)`).
    pub fn acquire_session_lease(
        &mut self,
        client_id: u64,
        current_mode: UplinkMode,
        actions: &mut Vec<ExtensionAction>,
    ) -> u32 {
        *self.client_leases.entry(client_id).or_insert(0) += 1;
        self.inc_interactive_ref(current_mode, actions);
        self.interactive_refs
    }

    /// Release one session-scoped Interactive lease (`domain.session(release_interactive)`).
    pub fn release_session_lease(
        &mut self,
        client_id: u64,
        actions: &mut Vec<ExtensionAction>,
    ) -> u32 {
        if let Some(cnt) = self.client_leases.get_mut(&client_id) {
            if *cnt > 0 {
                *cnt -= 1;
                if *cnt == 0 {
                    self.client_leases.remove(&client_id);
                }
                self.dec_interactive_ref(actions);
            }
        }
        self.interactive_refs
    }

    /// Enqueue a write action into the global FIFO queue and start immediately if idle.
    pub fn enqueue(
        &mut self,
        req: WriteRequest,
        current_mode: UplinkMode,
        now: Instant,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        self.queue.push_back(req);
        self.try_start_next(current_mode, now, alloc_req_id, actions);
    }

    /// Handle `ServerMsg::CallResult` for an active write action.
    #[allow(clippy::too_many_arguments)]
    pub fn on_call_result(
        &mut self,
        local_req_id: u64,
        status: ResponseStatus,
        codec: CodecKind,
        payload: &[u8],
        error: Option<String>,
        rtt_ms: f32,
        current_mode: UplinkMode,
        now: Instant,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) -> Option<CompletedWriteInfo> {
        let matches = self
            .active
            .as_ref()
            .is_some_and(|a| a.local_req_id == local_req_id);
        if !matches {
            return None;
        }
        let finished = self.active.take().unwrap();

        let data = decode_call_payload(codec, payload);
        let ok = status == ResponseStatus::Ok;
        let (err_code, status_str) = map_response_status(status);
        let err_msg = if ok {
            None
        } else {
            error
                .or_else(|| {
                    data.get("error")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .or_else(|| {
                    data.get("reason")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .or_else(|| Some(format!("call failed with status '{status_str}'")))
        };

        if !finished.req.internal_only && !finished.client_disconnected {
            let body = DomainActionResponse {
                ok,
                status: status_str.to_string(),
                code: if ok {
                    "OK".to_string()
                } else {
                    err_code.as_str().to_string()
                },
                data,
                error: err_msg.clone(),
                rtt_ms: f64::from(rtt_ms),
            };
            let encoded = rmp_serde::to_vec_named(&body).unwrap_or_default();
            actions.push(ExtensionAction::SendExtResp {
                client_id: finished.req.client_id,
                client_req_id: finished.req.client_req_id,
                ok,
                error_code: (!ok).then(|| err_code.as_str().to_string()),
                error: err_msg,
                payload: encoded,
            });
        }

        // Keep Interactive seamlessly only when the next queued write also needs auto_interactive;
        // otherwise release our ref first so a non-auto_interactive waiter cannot sneak in or get
        // clobbered by a trailing SetReadonly.
        let next_is_auto_interactive = self
            .queue
            .front()
            .is_some_and(|next| next.auto_interactive);

        if finished.holds_interactive_ref && next_is_auto_interactive {
            let effective_mode = if self.elevated_from_readonly {
                UplinkMode::Interactive
            } else {
                current_mode
            };
            self.try_start_next(effective_mode, now, alloc_req_id, actions);
            self.dec_interactive_ref(actions);
        } else {
            let actions_before = actions.len();
            if finished.holds_interactive_ref {
                self.dec_interactive_ref(actions);
            }
            let dropped_to_readonly = actions[actions_before..].iter().any(|a| {
                matches!(
                    a,
                    ExtensionAction::LocalControl {
                        action: ControlAction::SetReadonly
                    }
                )
            });
            let next_mode = if dropped_to_readonly {
                UplinkMode::ReadOnly
            } else {
                current_mode
            };
            self.try_start_next(next_mode, now, alloc_req_id, actions);
        }

        Some(CompletedWriteInfo {
            domain: finished.req.domain,
            method: finished.req.method,
            ok,
        })
    }

    /// Periodic tick to expire lock timeouts in the queue and failsafe-timeout orphaned active calls.
    pub fn on_tick(
        &mut self,
        now: Instant,
        current_mode: UplinkMode,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) -> bool {
        let mut status_changed = false;

        // 1. Expire queued requests whose lock_timeout has elapsed.
        let mut remaining = VecDeque::with_capacity(self.queue.len());
        while let Some(req) = self.queue.pop_front() {
            if now.saturating_duration_since(req.enqueued_at) >= req.lock_timeout {
                status_changed = true;
                if !req.internal_only {
                    emit_error_resp(
                        req.client_id,
                        req.client_req_id,
                        DomainErrorCode::WriteLockTimeout,
                        format!(
                            "timed out waiting for global write lock ({}ms)",
                            req.lock_timeout.as_millis()
                        ),
                        actions,
                    );
                }
            } else {
                remaining.push_back(req);
            }
        }
        self.queue = remaining;

        // 2. Failsafe guard if an active call exceeds timeout_ms + 5s without any CallResult.
        if let Some(active) = self.active.as_ref() {
            let hard_limit = Duration::from_millis(u64::from(active.req.timeout_ms) + 5_000);
            if now.saturating_duration_since(active.started_at) >= hard_limit {
                let expired = self.active.take().unwrap();
                status_changed = true;
                if !expired.req.internal_only && !expired.client_disconnected {
                    emit_error_resp(
                        expired.req.client_id,
                        expired.req.client_req_id,
                        DomainErrorCode::TimeoutUncertain,
                        "write call timed out without response; do not blindly retry".into(),
                        actions,
                    );
                }
                self.try_start_next(current_mode, now, alloc_req_id, actions);
                if expired.holds_interactive_ref {
                    self.dec_interactive_ref(actions);
                }
            }
        } else if !self.queue.is_empty() {
            self.try_start_next(current_mode, now, alloc_req_id, actions);
            status_changed = true;
        }

        status_changed
    }

    /// Clean up all leases, queued actions, and active-call metadata for a disconnected client.
    pub fn on_client_disconnected(
        &mut self,
        client_id: u64,
        actions: &mut Vec<ExtensionAction>,
    ) -> bool {
        let mut changed = false;

        let before_q = self.queue.len();
        self.queue.retain(|r| r.client_id != client_id || r.internal_only);
        if self.queue.len() != before_q {
            changed = true;
        }

        if let Some(leases) = self.client_leases.remove(&client_id) {
            if leases > 0 {
                changed = true;
                for _ in 0..leases {
                    self.dec_interactive_ref(actions);
                }
            }
        }

        if let Some(active) = self.active.as_mut() {
            if active.req.client_id == client_id {
                active.client_disconnected = true;
                changed = true;
            }
        }

        changed
    }

    /// React to external uplink mode changes (including hardware Kill Switch!).
    pub fn on_uplink_mode_changed(
        &mut self,
        mode: UplinkMode,
        actions: &mut Vec<ExtensionAction>,
    ) -> bool {
        if mode != UplinkMode::ReadOnly {
            return false;
        }

        let mut changed = self.interactive_refs > 0
            || self.active.is_some()
            || !self.queue.is_empty()
            || !self.client_leases.is_empty();

        self.client_leases.clear();
        self.interactive_refs = 0;
        self.elevated_from_readonly = false;

        if let Some(active) = self.active.as_ref() {
            if active.req.auto_interactive {
                let aborted = self.active.take().unwrap();
                changed = true;
                if !aborted.req.internal_only && !aborted.client_disconnected {
                    emit_error_resp(
                        aborted.req.client_id,
                        aborted.req.client_req_id,
                        DomainErrorCode::KillSwitchTriggered,
                        "hardware kill switch or ReadOnly transition aborted write action".into(),
                        actions,
                    );
                }
            }
        }

        let mut remaining = VecDeque::new();
        while let Some(req) = self.queue.pop_front() {
            if req.auto_interactive {
                changed = true;
                if !req.internal_only {
                    emit_error_resp(
                        req.client_id,
                        req.client_req_id,
                        DomainErrorCode::KillSwitchTriggered,
                        "hardware kill switch or ReadOnly transition aborted queued write action"
                            .into(),
                        actions,
                    );
                }
            } else {
                remaining.push_back(req);
            }
        }
        self.queue = remaining;

        changed
    }

    fn try_start_next(
        &mut self,
        current_mode: UplinkMode,
        now: Instant,
        alloc_req_id: &mut impl FnMut() -> u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        if self.active.is_some() {
            return;
        }

        while let Some(req) = self.queue.pop_front() {
            // Check lock timeout before dispatching.
            if now.saturating_duration_since(req.enqueued_at) >= req.lock_timeout {
                if !req.internal_only {
                    emit_error_resp(
                        req.client_id,
                        req.client_req_id,
                        DomainErrorCode::WriteLockTimeout,
                        format!(
                            "timed out waiting for global write lock ({}ms)",
                            req.lock_timeout.as_millis()
                        ),
                        actions,
                    );
                }
                continue;
            }

            let effective_mode = if self.interactive_refs > 0 && self.elevated_from_readonly {
                UplinkMode::Interactive
            } else {
                current_mode
            };

            if !req.auto_interactive && effective_mode == UplinkMode::ReadOnly {
                if !req.internal_only {
                    emit_error_resp(
                        req.client_id,
                        req.client_req_id,
                        DomainErrorCode::ReadonlyMode,
                        "daemon is in ReadOnly mode and auto_interactive=false".into(),
                        actions,
                    );
                }
                continue;
            }

            let holds_interactive_ref = req.auto_interactive;
            if holds_interactive_ref {
                self.inc_interactive_ref(effective_mode, actions);
            }

            let local_req_id = alloc_req_id();
            let ns = format!("domain.{}", req.domain);
            actions.push(ExtensionAction::LocalCall {
                local_req_id,
                ns,
                method: req.method.clone(),
                params: req.params_minipack.clone(),
                codec: CodecKind::MiniPack,
                allow_hardware_click: req.allow_hardware_click,
                streaming: false,
                idle_timeout_ms: req.timeout_ms,
                max_sack_rounds: 3,
            });

            self.active = Some(ActiveWrite {
                local_req_id,
                req,
                holds_interactive_ref,
                started_at: now,
                client_disconnected: false,
            });
            return;
        }
    }

    fn inc_interactive_ref(
        &mut self,
        current_mode: UplinkMode,
        actions: &mut Vec<ExtensionAction>,
    ) {
        if self.interactive_refs == 0 {
            if current_mode == UplinkMode::ReadOnly {
                self.elevated_from_readonly = true;
                actions.push(ExtensionAction::LocalControl {
                    action: ControlAction::SetInteractive,
                });
            } else {
                // Respect manually enabled Interactive mode (Spec §9 #6).
                self.elevated_from_readonly = false;
            }
        }
        self.interactive_refs = self.interactive_refs.saturating_add(1);
    }

    fn dec_interactive_ref(&mut self, actions: &mut Vec<ExtensionAction>) {
        self.interactive_refs = self.interactive_refs.saturating_sub(1);
        if self.interactive_refs == 0 && self.elevated_from_readonly {
            self.elevated_from_readonly = false;
            actions.push(ExtensionAction::LocalControl {
                action: ControlAction::SetReadonly,
            });
        }
    }
}

fn decode_call_payload(codec: CodecKind, payload: &[u8]) -> Value {
    if payload.is_empty() {
        return Value::Null;
    }
    if codec == CodecKind::MiniPack {
        if let Ok(mp) = minipack::decode(payload) {
            return mp_to_json(&mp);
        }
    }
    Value::String(String::from_utf8_lossy(payload).into_owned())
}

pub fn map_response_status(status: ResponseStatus) -> (DomainErrorCode, &'static str) {
    match status {
        ResponseStatus::Ok | ResponseStatus::StreamFinal => (DomainErrorCode::AddonError, "ok"),
        ResponseStatus::TimeoutUncertain => (DomainErrorCode::TimeoutUncertain, "timeout_uncertain"),
        ResponseStatus::UplinkDisabled => (DomainErrorCode::ReadonlyMode, "uplink_disabled"),
        ResponseStatus::BadParams => (DomainErrorCode::InvalidParams, "bad_params"),
        ResponseStatus::NoHandler => (DomainErrorCode::NoHandler, "no_handler"),
        ResponseStatus::Unreadable => (DomainErrorCode::Unreadable, "unreadable"),
        ResponseStatus::Busy => (DomainErrorCode::Busy, "busy"),
        ResponseStatus::Rejected => (DomainErrorCode::Rejected, "rejected"),
        ResponseStatus::Expired => (DomainErrorCode::Expired, "expired"),
        ResponseStatus::PendingClick => (DomainErrorCode::AddonError, "pending_click"),
        ResponseStatus::Failed => (DomainErrorCode::AddonError, "failed"),
    }
}

fn emit_error_resp(
    client_id: u64,
    client_req_id: u64,
    code: DomainErrorCode,
    message: String,
    actions: &mut Vec<ExtensionAction>,
) {
    let body = DomainActionResponse {
        ok: false,
        status: code.as_str().to_ascii_lowercase(),
        code: code.as_str().to_string(),
        data: Value::Null,
        error: Some(message.clone()),
        rtt_ms: 0.0,
    };
    let payload = rmp_serde::to_vec_named(&body).unwrap_or_default();
    actions.push(ExtensionAction::SendExtResp {
        client_id,
        client_req_id,
        ok: false,
        error_code: Some(code.as_str().to_string()),
        error: Some(message),
        payload,
    });
}
