//! `WowDomainsExtension`: implements `wb_daemon::DaemonExtension` for Layer 2 game domains.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use tracing::{debug, info, warn};
use wb_daemon::{DaemonExtension, ExtensionAction, ExtensionContext};
use wb_proto::minipack::{self, MpValue};
use wb_types::input::UplinkMode;
use wb_types::ipc::{ClientLifecycleEvent, QueryItemReq, ServerMsg};
use wb_types::proto::{CodecKind, ResponseStatus};
use wd_types::{
    CombatDispatchAck, CombatDispatchRequest, DispatchOutcome, DomainActionRequest, DomainError,
    DomainErrorCode, DomainEventEnvelope, DomainGetRequest, DomainGetResponse, DomainInfoResponse,
    DomainSessionRequest, DomainSessionResponse, SessionOp, SubscribeRequest, SubscribeResponse,
    UnsubscribeRequest, UnsubscribeResponse, CHANNEL_COMBAT_DISPATCH, CHANNEL_DOMAIN_ACTION,
    CHANNEL_DOMAIN_GET, CHANNEL_DOMAIN_INFO, CHANNEL_DOMAIN_SESSION, CHANNEL_DOMAIN_SUBSCRIBE,
    CHANNEL_DOMAIN_UNSUBSCRIBE,
};

use crate::cache::{build_cache_key, default_ttl_ms, QueryWaiter, SharedQueryCache};
use crate::clients::ClientTracker;
use crate::combat_dispatch::CombatDispatcher;
use crate::decoder::combat::{
    decode_boss_alert_event, decode_boss_engage_event, decode_cast_event,
    decode_combat_state_event, decode_countdown_event, decode_encounter_event,
    decode_meter_reset_event, decode_meter_updated_event, decode_player_dead_event,
};
use crate::decoder::core::decode_app_changed_event;
use crate::decoder::inventory::{
    decode_inventory_changed_event, decode_loot_item_event, decode_loot_money_event,
};
use crate::decoder::social::{
    decode_group_changed_event, decode_raid_target_changed_event, decode_ready_check_event,
};
use crate::decoder::{json_to_mp, mp_to_json};
use crate::store::{now_unix_ns, DomainStore};
use crate::subscriptions::SubscriptionManager;
use crate::write_arbiter::{map_response_status, WriteArbiter, WriteRequest};

/// Layer 2 `wow-bridge-domains` daemon extension plugged into `wb-daemon`.
pub struct WowDomainsExtension {
    store: DomainStore,
    cache: SharedQueryCache,
    arbiter: WriteArbiter,
    dispatcher: CombatDispatcher,
    subs: SubscriptionManager,
    clients: ClientTracker,
    next_local_req_id: u64,
    query_interactive_refs: HashSet<u64>,
    query_actionbars_reqs: HashSet<u64>,
}

impl Default for WowDomainsExtension {
    fn default() -> Self {
        Self::new()
    }
}

impl WowDomainsExtension {
    pub fn new() -> Self {
        Self {
            store: DomainStore::new(),
            cache: SharedQueryCache::new(),
            arbiter: WriteArbiter::new(),
            dispatcher: CombatDispatcher::new(),
            subs: SubscriptionManager::new(),
            clients: ClientTracker::new(),
            next_local_req_id: 1,
            query_interactive_refs: HashSet::new(),
            query_actionbars_reqs: HashSet::new(),
        }
    }

    pub fn store(&self) -> &DomainStore {
        &self.store
    }

    pub fn cache(&self) -> &SharedQueryCache {
        &self.cache
    }

    pub fn arbiter(&self) -> &WriteArbiter {
        &self.arbiter
    }

    pub fn dispatcher(&self) -> &CombatDispatcher {
        &self.dispatcher
    }

    pub fn dispatcher_mut(&mut self) -> &mut CombatDispatcher {
        &mut self.dispatcher
    }

    fn alloc_local_req_id(&mut self) -> u64 {
        let id = self.next_local_req_id;
        self.next_local_req_id = self.next_local_req_id.wrapping_add(1).max(1);
        id
    }

    fn sync_runtime_core_state(&mut self, now: Instant, actions: &mut Vec<ExtensionAction>) {
        let client_snap = self.clients.snapshot(&self.subs, &self.arbiter);
        let d1 = self.store.set_external_clients(client_snap);
        if !d1.is_empty() {
            self.subs.publish_delta(d1, &self.store, now, actions);
        }

        let lock_snap = self.arbiter.status();
        let d2 = self.store.set_write_lock(lock_snap);
        if !d2.is_empty() {
            self.subs.publish_delta(d2, &self.store, now, actions);
        }
    }

    fn handle_subscribe(
        &mut self,
        client_id: u64,
        client_req_id: u64,
        payload: &[u8],
        now: Instant,
        actions: &mut Vec<ExtensionAction>,
    ) {
        let req: SubscribeRequest = if payload.is_empty() {
            SubscribeRequest::default()
        } else {
            match rmp_serde::from_slice(payload) {
                Ok(r) => r,
                Err(e) => {
                    send_err(
                        actions,
                        client_id,
                        client_req_id,
                        DomainErrorCode::InvalidParams,
                        format!("invalid domain.subscribe payload: {e}"),
                    );
                    return;
                }
            }
        };

        match self.subs.subscribe(
            client_id,
            &req.domains,
            req.include_events,
            req.push_min_interval_ms,
            &self.store,
            now,
        ) {
            Ok((subscribed, snap_action)) => {
                let resp = SubscribeResponse {
                    subscribed,
                    rev: self.store.rev(),
                };
                send_ok(actions, client_id, client_req_id, &resp);
                // Unicast aligned snapshot right after ExtResp (Spec §5.2(1)).
                actions.push(snap_action);
                self.sync_runtime_core_state(now, actions);
            }
            Err(err) => {
                send_err(actions, client_id, client_req_id, err.code, err.message);
            }
        }
    }

    fn handle_unsubscribe(
        &mut self,
        client_id: u64,
        client_req_id: u64,
        payload: &[u8],
        now: Instant,
        actions: &mut Vec<ExtensionAction>,
    ) {
        let req: UnsubscribeRequest = if payload.is_empty() {
            UnsubscribeRequest::default()
        } else {
            match rmp_serde::from_slice(payload) {
                Ok(r) => r,
                Err(e) => {
                    send_err(
                        actions,
                        client_id,
                        client_req_id,
                        DomainErrorCode::InvalidParams,
                        format!("invalid domain.unsubscribe payload: {e}"),
                    );
                    return;
                }
            }
        };

        let subscribed = self.subs.unsubscribe(client_id, &req.domains);
        send_ok(
            actions,
            client_id,
            client_req_id,
            &UnsubscribeResponse { subscribed },
        );
        self.sync_runtime_core_state(now, actions);
    }

    fn handle_get(
        &mut self,
        client_id: u64,
        client_req_id: u64,
        payload: &[u8],
        ctx: &mut ExtensionContext<'_>,
        now: Instant,
    ) {
        let req: DomainGetRequest = match rmp_serde::from_slice(payload) {
            Ok(r) => r,
            Err(e) => {
                send_err(
                    ctx.actions,
                    client_id,
                    client_req_id,
                    DomainErrorCode::InvalidParams,
                    format!("invalid domain.get payload: {e}"),
                );
                return;
            }
        };

        if req.domain.is_empty() || req.method.is_empty() {
            send_err(
                ctx.actions,
                client_id,
                client_req_id,
                DomainErrorCode::InvalidParams,
                "domain and method are required",
            );
            return;
        }

        // Fast path: in-memory state snapshot read (no uplink).
        if req.method == "state" {
            if req.require_active && req.domain != "core" {
                if let Err(err) = self
                    .store
                    .check_capability_active(&req.domain, &req.capability, true)
                {
                    send_err(ctx.actions, client_id, client_req_id, err.code, err.message);
                    return;
                }
            }
            match self.store.read_state_value(&req.domain, &req.capability) {
                Ok(data) => {
                    send_ok(
                        ctx.actions,
                        client_id,
                        client_req_id,
                        &DomainGetResponse {
                            data,
                            from_cache: true,
                            age_ms: 0,
                            rtt_ms: 0.0,
                        },
                    );
                }
                Err(err) => {
                    send_err(ctx.actions, client_id, client_req_id, err.code, err.message);
                }
            }
            return;
        }

        if req.require_active {
            if let Err(err) = self
                .store
                .check_capability_active(&req.domain, &req.capability, true)
            {
                send_err(ctx.actions, client_id, client_req_id, err.code, err.message);
                return;
            }
        }

        let cache_key = build_cache_key(&req.domain, &req.method, &req.params);
        let ttl_ms = req
            .max_age_ms
            .unwrap_or_else(|| default_ttl_ms(&req.domain, &req.method));
        let max_age = Duration::from_millis(ttl_ms);

        match req.cache_policy {
            wd_types::CachePolicy::Default => {
                if let Some((data, age_ms)) = self.cache.lookup(&cache_key, max_age, now) {
                    send_ok(
                        ctx.actions,
                        client_id,
                        client_req_id,
                        &DomainGetResponse {
                            data,
                            from_cache: true,
                            age_ms,
                            rtt_ms: 0.0,
                        },
                    );
                    return;
                }
            }
            wd_types::CachePolicy::CacheOnly => {
                if let Some((data, age_ms)) = self.cache.lookup_cache_only(&cache_key, max_age, now)
                {
                    send_ok(
                        ctx.actions,
                        client_id,
                        client_req_id,
                        &DomainGetResponse {
                            data,
                            from_cache: true,
                            age_ms,
                            rtt_ms: 0.0,
                        },
                    );
                } else {
                    send_err(
                        ctx.actions,
                        client_id,
                        client_req_id,
                        DomainErrorCode::CacheMiss,
                        format!("cache miss for '{cache_key}'"),
                    );
                }
                return;
            }
            wd_types::CachePolicy::Refresh => {}
        }

        let waiter = QueryWaiter {
            client_id,
            client_req_id,
        };
        if req.cache_policy != wd_types::CachePolicy::Refresh
            && self.cache.try_coalesce(&cache_key, waiter)
        {
            debug!(key = %cache_key, client_id, "coalesced concurrent domain.get into in-flight LocalQuery");
            return;
        }

        if ctx.uplink_mode == UplinkMode::ReadOnly && !req.auto_interactive {
            send_err(
                ctx.actions,
                client_id,
                client_req_id,
                DomainErrorCode::ReadonlyMode,
                "daemon is in ReadOnly mode; switch to Interactive or pass auto_interactive=true",
            );
            return;
        }

        let local_req_id = self.alloc_local_req_id();
        let client_name = self.clients.client_name(client_id);
        info!(
            client_id,
            client_name = %client_name,
            local_req_id,
            domain = %req.domain,
            capability = %req.capability,
            method = %req.method,
            cache_policy = ?req.cache_policy,
            auto_interactive = req.auto_interactive,
            "dispatching uplink domain.get query"
        );
        if req.auto_interactive {
            self.arbiter
                .acquire_internal_ref(ctx.uplink_mode, ctx.actions);
            self.query_interactive_refs.insert(local_req_id);
        }
        if req.domain == "character" && req.method == "actionbars.snapshot" {
            self.query_actionbars_reqs.insert(local_req_id);
        }

        let params_bytes = minipack::encode(&json_to_mp(&req.params), true);
        self.cache
            .register_inflight(local_req_id, cache_key, waiter, now);

        ctx.emit(ExtensionAction::LocalQuery {
            local_req_id,
            items: vec![QueryItemReq {
                ns: format!("domain.{}", req.domain),
                method: req.method,
                params: params_bytes,
                codec: CodecKind::MiniPack,
            }],
            idle_timeout_ms: req.timeout_ms.max(200),
            max_retries: 2,
            retry_on_chunk_loss: true,
            max_sack_rounds: 3,
        });

        if req.auto_interactive {
            self.sync_runtime_core_state(now, ctx.actions);
        }
    }

    fn handle_action(
        &mut self,
        client_id: u64,
        client_req_id: u64,
        payload: &[u8],
        ctx: &mut ExtensionContext<'_>,
        now: Instant,
    ) {
        let req: DomainActionRequest = match rmp_serde::from_slice(payload) {
            Ok(r) => r,
            Err(e) => {
                send_err(
                    ctx.actions,
                    client_id,
                    client_req_id,
                    DomainErrorCode::InvalidParams,
                    format!("invalid domain.action payload: {e}"),
                );
                return;
            }
        };

        if req.domain.is_empty() || req.method.is_empty() {
            send_err(
                ctx.actions,
                client_id,
                client_req_id,
                DomainErrorCode::InvalidParams,
                "domain and method are required",
            );
            return;
        }

        if let Err(err) = self
            .store
            .check_capability_active(&req.domain, &req.capability, true)
        {
            send_err(ctx.actions, client_id, client_req_id, err.code, err.message);
            return;
        }

        let params_minipack = minipack::encode(&json_to_mp(&req.params), true);
        let client_name = self.clients.client_name(client_id);
        info!(
            client_id,
            client_name = %client_name,
            domain = %req.domain,
            capability = %req.capability,
            method = %req.method,
            auto_interactive = req.auto_interactive,
            "enqueued uplink domain.action"
        );
        let write_req = WriteRequest {
            client_id,
            client_req_id,
            client_name,
            domain: req.domain,
            capability: req.capability,
            method: req.method,
            params_minipack,
            auto_interactive: req.auto_interactive,
            allow_hardware_click: req.allow_hardware_click,
            timeout_ms: req.timeout_ms.max(500),
            lock_timeout: Duration::from_millis(req.lock_timeout_ms.max(100)),
            enqueued_at: now,
            internal_only: false,
        };

        let mut next_id = self.next_local_req_id;
        self.arbiter.enqueue(
            write_req,
            ctx.uplink_mode,
            now,
            &mut || {
                let id = next_id;
                next_id = next_id.wrapping_add(1).max(1);
                id
            },
            ctx.actions,
        );
        self.next_local_req_id = next_id;
        self.sync_runtime_core_state(now, ctx.actions);
    }

    fn handle_session(
        &mut self,
        client_id: u64,
        client_req_id: u64,
        payload: &[u8],
        ctx: &mut ExtensionContext<'_>,
        now: Instant,
    ) {
        let req: DomainSessionRequest = match rmp_serde::from_slice(payload) {
            Ok(r) => r,
            Err(e) => {
                send_err(
                    ctx.actions,
                    client_id,
                    client_req_id,
                    DomainErrorCode::InvalidParams,
                    format!("invalid domain.session payload: {e}"),
                );
                return;
            }
        };

        match req.op {
            SessionOp::Register => {
                if let Some(role) = req.role.filter(|r| !r.trim().is_empty()) {
                    self.clients.set_role(client_id, role);
                }
            }
            SessionOp::BindApp => {
                let Some(app_id) = req.app_id.filter(|s| !s.trim().is_empty()) else {
                    send_err(
                        ctx.actions,
                        client_id,
                        client_req_id,
                        DomainErrorCode::InvalidParams,
                        "bind_app requires non-empty app_id",
                    );
                    return;
                };
                self.clients
                    .bind_app(client_id, app_id, req.auto_stop_on_disconnect);
            }
            SessionOp::UnbindApp => {
                let Some(app_id) = req.app_id.filter(|s| !s.trim().is_empty()) else {
                    send_err(
                        ctx.actions,
                        client_id,
                        client_req_id,
                        DomainErrorCode::InvalidParams,
                        "unbind_app requires non-empty app_id",
                    );
                    return;
                };
                self.clients.unbind_app(client_id, &app_id);
            }
            SessionOp::AcquireInteractive => {
                self.arbiter
                    .acquire_session_lease(client_id, ctx.uplink_mode, ctx.actions);
            }
            SessionOp::ReleaseInteractive => {
                self.arbiter.release_session_lease(client_id, ctx.actions);
                if self.arbiter.client_lease_count(client_id) == 0 {
                    let _ = self.dispatcher.abort_client(
                        client_id,
                        DispatchOutcome::AbortedSafety,
                        "INTERACTIVE_LEASE_RELEASED",
                        self.store.rev(),
                        ctx.actions,
                    );
                }
            }
        }

        let resp = DomainSessionResponse {
            ok: true,
            client_id,
            interactive_refs: self.arbiter.interactive_refs(),
            bound_apps: self.clients.bound_apps(client_id),
        };
        send_ok(actions_from_ctx(ctx), client_id, client_req_id, &resp);
        self.sync_runtime_core_state(now, ctx.actions);
    }

    fn handle_combat_dispatch(
        &mut self,
        client_id: u64,
        client_req_id: u64,
        payload: &[u8],
        ctx: &mut ExtensionContext<'_>,
        now: Instant,
    ) {
        let req: CombatDispatchRequest = match rmp_serde::from_slice(payload) {
            Ok(r) => r,
            Err(e) => {
                send_err(
                    ctx.actions,
                    client_id,
                    client_req_id,
                    DomainErrorCode::InvalidParams,
                    format!("invalid combat.dispatch payload: {e}"),
                );
                return;
            }
        };

        match req {
            CombatDispatchRequest::Configure { policy, actionbars } => {
                self.dispatcher.configure(policy, actionbars);
                let status = self.dispatcher.status();
                send_ok(ctx.actions, client_id, client_req_id, &status);
            }
            CombatDispatchRequest::UpdateActionbars { slots } => {
                self.dispatcher.set_actionbars(slots);
                let status = self.dispatcher.status();
                send_ok(ctx.actions, client_id, client_req_id, &status);
            }
            CombatDispatchRequest::Submit { intent } => {
                let mut next_id = self.next_local_req_id;
                let mut post_actions = Vec::new();
                let has_lease = self.arbiter.client_lease_count(client_id) > 0;
                let ack = self.dispatcher.submit(
                    client_id,
                    intent,
                    &self.store,
                    now,
                    ctx.uplink_mode,
                    has_lease,
                    self.arbiter.is_busy(),
                    &mut || {
                        let id = next_id;
                        next_id = next_id.wrapping_add(1).max(1);
                        id
                    },
                    &mut post_actions,
                );
                self.next_local_req_id = next_id;
                send_ok(ctx.actions, client_id, client_req_id, &ack);
                ctx.actions.extend(post_actions);
            }
            CombatDispatchRequest::Cancel { intent_id } => {
                let mut post_actions = Vec::new();
                let ack = self
                    .dispatcher
                    .cancel(client_id, intent_id, self.store.rev(), &mut post_actions);
                send_ok(ctx.actions, client_id, client_req_id, &ack);
                ctx.actions.extend(post_actions);
            }
            CombatDispatchRequest::AbortAll => {
                let mut post_actions = Vec::new();
                let aborted = self.dispatcher.abort_client(
                    client_id,
                    DispatchOutcome::Canceled,
                    "CLIENT_ABORT_ALL",
                    self.store.rev(),
                    &mut post_actions,
                );
                let ack = CombatDispatchAck {
                    ok: true,
                    accepted: true,
                    intent_id: None,
                    detail: Some(format!("aborted {aborted} intent(s)")),
                    receipt: None,
                };
                send_ok(ctx.actions, client_id, client_req_id, &ack);
                ctx.actions.extend(post_actions);
            }
            CombatDispatchRequest::Status => {
                let status = self.dispatcher.status();
                send_ok(ctx.actions, client_id, client_req_id, &status);
            }
        }
    }

    fn handle_info(
        &self,
        client_id: u64,
        client_req_id: u64,
        ctx: &mut ExtensionContext<'_>,
    ) {
        let uplink_mode = match ctx.uplink_mode {
            UplinkMode::ReadOnly => "readonly",
            UplinkMode::Interactive => "interactive",
        };
        let (loaded_domains, active_caps) = match self.store.hub.as_ref() {
            Some(h) => (h.loaded_domains.clone(), h.active_caps.clone()),
            None => (Vec::new(), Vec::new()),
        };

        let resp = DomainInfoResponse {
            daemon_version: env!("CARGO_PKG_VERSION").to_string(),
            epoch_id: self.store.epoch_id(),
            rev: self.store.rev(),
            uplink_mode: uplink_mode.to_string(),
            loaded_domains,
            active_caps,
            external_clients: self.clients.snapshot(&self.subs, &self.arbiter),
            write_lock: self.arbiter.status(),
            cache: self.cache.metrics(),
        };
        send_ok(ctx.actions, client_id, client_req_id, &resp);
    }

    fn handle_domain_event(
        &mut self,
        ns: &str,
        name: &str,
        seq: u16,
        lost: u16,
        received_at_ns: u64,
        codec: CodecKind,
        payload: &[u8],
        uplink_mode: UplinkMode,
        now: Instant,
        actions: &mut Vec<ExtensionAction>,
    ) {
        if !ns.starts_with("domain.") {
            return;
        }
        let val = if codec == CodecKind::MiniPack && !payload.is_empty() {
            minipack::decode(payload).unwrap_or(MpValue::Null)
        } else {
            MpValue::Null
        };

        let mut cast_event_for_dispatch = None;
        let env: Option<DomainEventEnvelope> = match (ns, name) {
            ("domain.core", "app.changed") => {
                self.cache.invalidate_core_registry();
                let ev = decode_app_changed_event(&val, seq, lost);
                Some(DomainEventEnvelope {
                    event: "core.app_changed".into(),
                    domain: "core".into(),
                    capability: "registry".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: serde_json::to_value(ev).unwrap_or(Value::Null),
                })
            }
            ("domain.combat", "cast") => {
                let ev = decode_cast_event(&val, seq, lost, received_at_ns);
                cast_event_for_dispatch = Some(ev.clone());
                Some(DomainEventEnvelope {
                    event: "combat.cast".into(),
                    domain: "combat".into(),
                    capability: "casting".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: serde_json::to_value(ev).unwrap_or(Value::Null),
                })
            }
            ("domain.combat", "combat.state") => {
                self.cache.invalidate_combat_meter();
                let ev = decode_combat_state_event(&val, seq, lost);
                Some(DomainEventEnvelope {
                    event: "combat.state".into(),
                    domain: "combat".into(),
                    capability: "events".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: serde_json::to_value(ev).unwrap_or(Value::Null),
                })
            }
            ("domain.combat", "encounter") => {
                let ev = decode_encounter_event(&val, seq, lost);
                Some(DomainEventEnvelope {
                    event: "combat.encounter".into(),
                    domain: "combat".into(),
                    capability: "events".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: serde_json::to_value(ev).unwrap_or(Value::Null),
                })
            }
            ("domain.combat", "player.dead") => {
                let ev = decode_player_dead_event(&val, seq, lost);
                Some(DomainEventEnvelope {
                    event: "combat.player_dead".into(),
                    domain: "combat".into(),
                    capability: "events".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: serde_json::to_value(ev).unwrap_or(Value::Null),
                })
            }
            ("domain.combat", "boss.alert") => {
                let ev = decode_boss_alert_event(&val, seq, lost);
                Some(DomainEventEnvelope {
                    event: "combat.boss_alert".into(),
                    domain: "combat".into(),
                    capability: "events".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: serde_json::to_value(ev).unwrap_or(Value::Null),
                })
            }
            ("domain.combat", "countdown") => {
                let ev = decode_countdown_event(&val, seq, lost);
                Some(DomainEventEnvelope {
                    event: "combat.countdown".into(),
                    domain: "combat".into(),
                    capability: "events".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: serde_json::to_value(ev).unwrap_or(Value::Null),
                })
            }
            ("domain.combat", "boss.engage") => {
                let ev = decode_boss_engage_event(&val, seq, lost);
                Some(DomainEventEnvelope {
                    event: "combat.boss_engage".into(),
                    domain: "combat".into(),
                    capability: "events".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: serde_json::to_value(ev).unwrap_or(Value::Null),
                })
            }
            ("domain.combat", "meter.updated") => {
                self.cache.invalidate_combat_meter();
                let ev = decode_meter_updated_event(&val, seq, lost);
                Some(DomainEventEnvelope {
                    event: "combat.meter_updated".into(),
                    domain: "combat".into(),
                    capability: "meter".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: serde_json::to_value(ev).unwrap_or(Value::Null),
                })
            }
            ("domain.combat", "meter.reset") => {
                self.cache.invalidate_combat_meter();
                let ev = decode_meter_reset_event(&val, seq, lost);
                Some(DomainEventEnvelope {
                    event: "combat.meter_reset".into(),
                    domain: "combat".into(),
                    capability: "meter".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: serde_json::to_value(ev).unwrap_or(Value::Null),
                })
            }
            ("domain.inventory", "changed") => {
                let ev = decode_inventory_changed_event(&val, seq, lost);
                self.cache.invalidate_inventory(Some(ev.source.as_str()));
                Some(DomainEventEnvelope {
                    event: "inventory.changed".into(),
                    domain: "inventory".into(),
                    capability: "items".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: serde_json::to_value(ev).unwrap_or(Value::Null),
                })
            }
            ("domain.inventory", "loot.item") => {
                let ev = decode_loot_item_event(&val, seq, lost);
                Some(DomainEventEnvelope {
                    event: "inventory.loot_item".into(),
                    domain: "inventory".into(),
                    capability: "loot".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: serde_json::to_value(ev).unwrap_or(Value::Null),
                })
            }
            ("domain.inventory", "loot.money") => {
                let ev = decode_loot_money_event(&val, seq, lost);
                Some(DomainEventEnvelope {
                    event: "inventory.loot_money".into(),
                    domain: "inventory".into(),
                    capability: "loot".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: serde_json::to_value(ev).unwrap_or(Value::Null),
                })
            }
            ("domain.auction", "ah.lifecycle") => Some(DomainEventEnvelope {
                event: "auction.lifecycle".into(),
                domain: "auction".into(),
                capability: "read".into(),
                seq,
                lost,
                received_at_ns,
                data: mp_to_json(&val),
            }),
            ("domain.auction", "sold") => Some(DomainEventEnvelope {
                event: "auction.sold".into(),
                domain: "auction".into(),
                capability: "read".into(),
                seq,
                lost,
                received_at_ns,
                data: mp_to_json(&val),
            }),
            ("domain.auction", "outbid") => Some(DomainEventEnvelope {
                event: "auction.outbid".into(),
                domain: "auction".into(),
                capability: "read".into(),
                seq,
                lost,
                received_at_ns,
                data: mp_to_json(&val),
            }),
            ("domain.auction", "trade.settled") => Some(DomainEventEnvelope {
                event: "auction.trade_settled".into(),
                domain: "auction".into(),
                capability: "trade".into(),
                seq,
                lost,
                received_at_ns,
                data: mp_to_json(&val),
            }),
            ("domain.character", "profile.changed") => {
                self.cache.invalidate_character(Some("profile"));
                Some(DomainEventEnvelope {
                    event: "character.profile_changed".into(),
                    domain: "character".into(),
                    capability: "profile".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: mp_to_json(&val),
                })
            }
            ("domain.character", "spellbook.changed") => {
                self.cache.invalidate_character(Some("spellbook"));
                Some(DomainEventEnvelope {
                    event: "character.spellbook_changed".into(),
                    domain: "character".into(),
                    capability: "spellbook".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: mp_to_json(&val),
                })
            }
            ("domain.character", "actionbars.changed") => {
                self.cache.invalidate_character(Some("actionbars"));
                Some(DomainEventEnvelope {
                    event: "character.actionbars_changed".into(),
                    domain: "character".into(),
                    capability: "actionbars".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: mp_to_json(&val),
                })
            }
            ("domain.social", "group.changed") => {
                self.cache.invalidate_social();
                let ev = decode_group_changed_event(&val, seq, lost);
                Some(DomainEventEnvelope {
                    event: "social.group_changed".into(),
                    domain: "social".into(),
                    capability: "group".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: serde_json::to_value(ev).unwrap_or(Value::Null),
                })
            }
            ("domain.social", "raid_target.changed") => {
                self.cache.invalidate_social();
                let ev = decode_raid_target_changed_event(&val, seq, lost);
                if self.store.note_lua_raid_targets(&ev.targets) {
                    Some(DomainEventEnvelope {
                        event: "social.raid_target_changed".into(),
                        domain: "social".into(),
                        capability: "group".into(),
                        seq,
                        lost,
                        received_at_ns,
                        data: serde_json::to_value(ev).unwrap_or(Value::Null),
                    })
                } else {
                    None
                }
            }
            ("domain.social", "ready_check") => {
                let ev = decode_ready_check_event(&val, seq, lost);
                Some(DomainEventEnvelope {
                    event: "social.ready_check".into(),
                    domain: "social".into(),
                    capability: "group".into(),
                    seq,
                    lost,
                    received_at_ns,
                    data: serde_json::to_value(ev).unwrap_or(Value::Null),
                })
            }
            _ => None,
        };

        if let Some(envelope) = env {
            self.subs
                .publish_event(&envelope, self.store.rev(), actions);
        }

        if let Some(ev) = cast_event_for_dispatch {
            let mut next_id = self.next_local_req_id;
            self.dispatcher.on_cast_event(
                &ev,
                &self.store,
                now,
                uplink_mode,
                self.arbiter.is_busy(),
                &mut || {
                    let id = next_id;
                    next_id = next_id.wrapping_add(1).max(1);
                    id
                },
                actions,
            );
            self.next_local_req_id = next_id;
        }
    }
}

impl DaemonExtension for WowDomainsExtension {
    fn name(&self) -> &'static str {
        "wow-domains"
    }

    fn on_epoch_changed(&mut self, ctx: &mut ExtensionContext<'_>) {
        info!("WoW epoch changed; resetting DomainStore and SharedQueryCache");
        let now = Instant::now();
        let _delta = self.store.on_epoch_changed();
        self.cache.invalidate_all();
        self.query_actionbars_reqs.clear();
        self.dispatcher.abort_all(
            DispatchOutcome::AbortedSafety,
            "WoW session reloaded (epoch changed)",
            self.store.rev(),
            ctx.actions,
        );

        // Fail any pending in-flight query waiters immediately on /reload.
        for waiters in self.cache.drain_inflight() {
            for w in waiters {
                send_err(
                    ctx.actions,
                    w.client_id,
                    w.client_req_id,
                    DomainErrorCode::CoreHubUnavailable,
                    "WoW session reloaded (epoch changed)",
                );
            }
        }
        for _ in self.query_interactive_refs.drain() {
            self.arbiter.release_internal_ref(ctx.actions);
        }

        self.subs
            .broadcast_epoch_snapshots(&self.store, now, ctx.actions);
        self.sync_runtime_core_state(now, ctx.actions);
    }

    fn on_server_msg(&mut self, msg: &ServerMsg, ctx: &mut ExtensionContext<'_>) {
        let now = Instant::now();
        match msg {
            ServerMsg::Manifest { epoch_id, .. } => {
                self.store.set_epoch_id(u64::from(*epoch_id));
            }
            ServerMsg::StateFrame {
                chat_open,
                cmd_box_open,
                slots,
                ..
            } => {
                let delta = self.store.apply_state_slots(slots);
                if delta.registry_changed {
                    self.cache.invalidate_core_registry();
                }
                if !delta.is_empty() {
                    self.subs
                        .publish_delta(delta, &self.store, now, ctx.actions);
                }
                self.dispatcher.on_safety_signal(
                    Some(*chat_open || *cmd_box_open),
                    None,
                    self.store.rev(),
                    ctx.actions,
                );
                let mut next_id = self.next_local_req_id;
                self.dispatcher.on_store_updated(
                    &self.store,
                    delta,
                    now,
                    ctx.uplink_mode,
                    self.arbiter.is_busy(),
                    &mut || {
                        let id = next_id;
                        next_id = next_id.wrapping_add(1).max(1);
                        id
                    },
                    ctx.actions,
                );
                self.next_local_req_id = next_id;
            }
            ServerMsg::Stream {
                ns,
                name,
                codec,
                payload,
                ..
            } => {
                let delta = self.store.apply_stream(ns, name, *codec, payload);
                if delta.registry_changed {
                    self.cache.invalidate_core_registry();
                }
                if !delta.is_empty() {
                    self.subs
                        .publish_delta(delta, &self.store, now, ctx.actions);
                }
            }
            ServerMsg::GlyphSnapshot {
                available, modules, ..
            } => {
                let delta = self.store.apply_glyph_snapshot(*available, modules);
                if !delta.is_empty() {
                    self.subs
                        .publish_delta(delta, &self.store, now, ctx.actions);
                }
                for entry in self.store.drain_combat_log_events() {
                    let envelope = DomainEventEnvelope {
                        event: "combat.log".into(),
                        domain: "combat".into(),
                        capability: "log".into(),
                        seq: (entry.seq & 0xFFFF) as u16,
                        lost: entry.lost.min(u32::from(u16::MAX)) as u16,
                        received_at_ns: entry.received_at_ns,
                        data: serde_json::to_value(&entry).unwrap_or(Value::Null),
                    };
                    self.subs
                        .publish_event(&envelope, self.store.rev(), ctx.actions);
                }
                for rt_ev in self.store.drain_raid_target_events() {
                    self.cache.invalidate_social();
                    let envelope = DomainEventEnvelope {
                        event: "social.raid_target_changed".into(),
                        domain: "social".into(),
                        capability: "group".into(),
                        seq: rt_ev.seq,
                        lost: rt_ev.lost,
                        received_at_ns: now_unix_ns(),
                        data: serde_json::to_value(&rt_ev).unwrap_or(Value::Null),
                    };
                    self.subs
                        .publish_event(&envelope, self.store.rev(), ctx.actions);
                }
                let mut next_id = self.next_local_req_id;
                self.dispatcher.on_store_updated(
                    &self.store,
                    delta,
                    now,
                    ctx.uplink_mode,
                    self.arbiter.is_busy(),
                    &mut || {
                        let id = next_id;
                        next_id = next_id.wrapping_add(1).max(1);
                        id
                    },
                    ctx.actions,
                );
                self.next_local_req_id = next_id;
            }
            ServerMsg::GlyphDelta {
                available,
                updated,
                removed,
                ..
            } => {
                let delta = self.store.apply_glyph_delta(*available, updated, removed);
                if !delta.is_empty() {
                    self.subs
                        .publish_delta(delta, &self.store, now, ctx.actions);
                }
                for entry in self.store.drain_combat_log_events() {
                    let envelope = DomainEventEnvelope {
                        event: "combat.log".into(),
                        domain: "combat".into(),
                        capability: "log".into(),
                        seq: (entry.seq & 0xFFFF) as u16,
                        lost: entry.lost.min(u32::from(u16::MAX)) as u16,
                        received_at_ns: entry.received_at_ns,
                        data: serde_json::to_value(&entry).unwrap_or(Value::Null),
                    };
                    self.subs
                        .publish_event(&envelope, self.store.rev(), ctx.actions);
                }
                for rt_ev in self.store.drain_raid_target_events() {
                    self.cache.invalidate_social();
                    let envelope = DomainEventEnvelope {
                        event: "social.raid_target_changed".into(),
                        domain: "social".into(),
                        capability: "group".into(),
                        seq: rt_ev.seq,
                        lost: rt_ev.lost,
                        received_at_ns: now_unix_ns(),
                        data: serde_json::to_value(&rt_ev).unwrap_or(Value::Null),
                    };
                    self.subs
                        .publish_event(&envelope, self.store.rev(), ctx.actions);
                }
                let mut next_id = self.next_local_req_id;
                self.dispatcher.on_store_updated(
                    &self.store,
                    delta,
                    now,
                    ctx.uplink_mode,
                    self.arbiter.is_busy(),
                    &mut || {
                        let id = next_id;
                        next_id = next_id.wrapping_add(1).max(1);
                        id
                    },
                    ctx.actions,
                );
                self.next_local_req_id = next_id;
            }
            ServerMsg::Event {
                ns,
                name,
                seq,
                lost,
                received_at_ns,
                codec,
                payload,
                ..
            } => {
                self.handle_domain_event(
                    ns,
                    name,
                    *seq,
                    *lost,
                    *received_at_ns,
                    *codec,
                    payload,
                    ctx.uplink_mode,
                    now,
                    ctx.actions,
                );
            }
            ServerMsg::Status(status) => {
                self.dispatcher.on_safety_signal(
                    None,
                    Some(status.foreground_ok),
                    self.store.rev(),
                    ctx.actions,
                );
                if status.uplink_mode == UplinkMode::ReadOnly {
                    self.dispatcher.abort_all(
                        DispatchOutcome::AbortedSafety,
                        "UPLINK_READONLY",
                        self.store.rev(),
                        ctx.actions,
                    );
                }
            }
            _ => {}
        }
    }

    fn on_ext_request(
        &mut self,
        client_id: u64,
        client_req_id: u64,
        channel: &str,
        payload: &[u8],
        ctx: &mut ExtensionContext<'_>,
    ) {
        let now = Instant::now();
        match channel {
            CHANNEL_DOMAIN_SUBSCRIBE => {
                self.handle_subscribe(client_id, client_req_id, payload, now, ctx.actions);
            }
            CHANNEL_DOMAIN_UNSUBSCRIBE => {
                self.handle_unsubscribe(client_id, client_req_id, payload, now, ctx.actions);
            }
            CHANNEL_DOMAIN_GET => {
                self.handle_get(client_id, client_req_id, payload, ctx, now);
            }
            CHANNEL_DOMAIN_ACTION => {
                self.handle_action(client_id, client_req_id, payload, ctx, now);
            }
            CHANNEL_DOMAIN_SESSION => {
                self.handle_session(client_id, client_req_id, payload, ctx, now);
            }
            CHANNEL_DOMAIN_INFO => {
                self.handle_info(client_id, client_req_id, ctx);
            }
            CHANNEL_COMBAT_DISPATCH => {
                self.handle_combat_dispatch(client_id, client_req_id, payload, ctx, now);
            }
            _ => {
                send_err(
                    ctx.actions,
                    client_id,
                    client_req_id,
                    DomainErrorCode::UnknownChannel,
                    format!("unknown extension channel '{channel}'"),
                );
            }
        }
    }

    fn on_local_rpc_msg(&mut self, msg: ServerMsg, ctx: &mut ExtensionContext<'_>) {
        let now = Instant::now();
        match msg {
            ServerMsg::QueryResult {
                client_req_id: local_req_id,
                results,
                rtt_ms,
                ..
            } => {
                let had_ref = self.query_interactive_refs.remove(&local_req_id);
                let is_actionbars = self.query_actionbars_reqs.remove(&local_req_id);
                if self.cache.contains_inflight(local_req_id) {
                    let first = results.into_iter().next();
                    match first {
                        Some(item) if item.status == ResponseStatus::Ok => {
                            let data = if item.codec == CodecKind::MiniPack && !item.payload.is_empty() {
                                minipack::decode(&item.payload)
                                    .map(|mp| mp_to_json(&mp))
                                    .unwrap_or(Value::Null)
                            } else {
                                Value::Null
                            };
                            if is_actionbars
                                || (item.ns == "domain.character"
                                    && item.method.contains("actionbars"))
                            {
                                self.dispatcher.update_actionbars_from_json(&data);
                            }
                            if let Some((waiters, _)) =
                                self.cache.complete_inflight(local_req_id, Some(data.clone()), now)
                            {
                                let resp = DomainGetResponse {
                                    data,
                                    from_cache: false,
                                    age_ms: 0,
                                    rtt_ms: f64::from(rtt_ms),
                                };
                                for w in waiters {
                                    send_ok(ctx.actions, w.client_id, w.client_req_id, &resp);
                                }
                            }
                        }
                        Some(item) => {
                            let (code, status_str) = map_response_status(item.status);
                            let data = if item.codec == CodecKind::MiniPack && !item.payload.is_empty() {
                                minipack::decode(&item.payload)
                                    .map(|mp| mp_to_json(&mp))
                                    .unwrap_or(Value::Null)
                            } else {
                                Value::Null
                            };
                            let err_msg = item
                                .error
                                .or_else(|| {
                                    data.get("error")
                                        .and_then(Value::as_str)
                                        .map(str::to_string)
                                })
                                .unwrap_or_else(|| format!("query failed with status '{status_str}'"));
                            if let Some((waiters, _)) =
                                self.cache.complete_inflight(local_req_id, None, now)
                            {
                                let err_payload = if data.is_null() {
                                    Vec::new()
                                } else {
                                    rmp_serde::to_vec_named(&data).unwrap_or_default()
                                };
                                for w in waiters {
                                    ctx.actions.push(ExtensionAction::SendExtResp {
                                        client_id: w.client_id,
                                        client_req_id: w.client_req_id,
                                        ok: false,
                                        error_code: Some(code.as_str().to_string()),
                                        error: Some(err_msg.clone()),
                                        payload: err_payload.clone(),
                                    });
                                }
                            }
                        }
                        None => {
                            if let Some((waiters, _)) =
                                self.cache.complete_inflight(local_req_id, None, now)
                            {
                                for w in waiters {
                                    send_err(
                                        ctx.actions,
                                        w.client_id,
                                        w.client_req_id,
                                        DomainErrorCode::AddonError,
                                        "empty QueryResult from daemon",
                                    );
                                }
                            }
                        }
                    }
                }
                if had_ref {
                    self.arbiter.release_internal_ref(ctx.actions);
                    self.sync_runtime_core_state(now, ctx.actions);
                }
            }
            ServerMsg::CallResult {
                client_req_id: local_req_id,
                status,
                codec,
                payload,
                error,
                rtt_ms,
            } => {
                let mut next_id = self.next_local_req_id;
                let completed = self.arbiter.on_call_result(
                    local_req_id,
                    status,
                    codec,
                    &payload,
                    error,
                    rtt_ms,
                    ctx.uplink_mode,
                    now,
                    &mut || {
                        let id = next_id;
                        next_id = next_id.wrapping_add(1).max(1);
                        id
                    },
                    ctx.actions,
                );
                self.next_local_req_id = next_id;

                if let Some(done) = completed {
                    if done.ok {
                        if done.domain == "core"
                            && matches!(
                                done.method.as_str(),
                                "app.start" | "app.stop" | "app.stop_all"
                            )
                        {
                            self.cache.invalidate_core_registry();
                        } else if done.domain == "inventory" {
                            self.cache.invalidate_inventory(None);
                        }
                    }
                    self.sync_runtime_core_state(now, ctx.actions);
                }
            }
            ServerMsg::PressKeyResult {
                client_req_id: local_req_id,
                status,
                error,
                ..
            } => {
                let mut next_id = self.next_local_req_id;
                let _ = self.dispatcher.on_press_key_result(
                    local_req_id,
                    status,
                    error,
                    &self.store,
                    now,
                    ctx.uplink_mode,
                    self.arbiter.is_busy(),
                    &mut || {
                        let id = next_id;
                        next_id = next_id.wrapping_add(1).max(1);
                        id
                    },
                    ctx.actions,
                );
                self.next_local_req_id = next_id;
            }
            _ => {}
        }
    }

    fn on_client_lifecycle(&mut self, ev: ClientLifecycleEvent, ctx: &mut ExtensionContext<'_>) {
        let now = Instant::now();
        match ev {
            ClientLifecycleEvent::Connected {
                client_id,
                client_name,
                sdk_version,
            } => {
                debug!(client_id, client = %client_name, sdk = %sdk_version, "external client connected");
                self.clients
                    .on_connected(client_id, client_name, sdk_version);
                self.sync_runtime_core_state(now, ctx.actions);
            }
            ClientLifecycleEvent::Disconnected { client_id } => {
                debug!(client_id, "external client disconnected; running full cleanup");
                self.subs.remove_client(client_id);
                self.cache.remove_client(client_id);
                self.dispatcher
                    .on_client_disconnected(client_id, self.store.rev(), ctx.actions);
                let _ = self.arbiter.on_client_disconnected(client_id, ctx.actions);
                let apps_to_stop = self.clients.on_disconnected(client_id);

                if !apps_to_stop.is_empty() && self.store.hub.is_some() {
                    let effective_mode = effective_uplink_mode(ctx.uplink_mode, ctx.actions);
                    let mut next_id = self.next_local_req_id;
                    for app_id in apps_to_stop {
                        info!(client_id, app_id = %app_id, "auto-stopping unbound app on client disconnect");
                        let params_minipack =
                            minipack::encode(&json_to_mp(&json!({ "app_id": app_id })), true);
                        let stop_req = WriteRequest {
                            client_id,
                            client_req_id: 0,
                            client_name: "daemon-cleanup".to_string(),
                            domain: "core".to_string(),
                            capability: "registry".to_string(),
                            method: "app.stop".to_string(),
                            params_minipack,
                            auto_interactive: true,
                            allow_hardware_click: false,
                            timeout_ms: 5_000,
                            lock_timeout: Duration::from_secs(5),
                            enqueued_at: now,
                            internal_only: true,
                        };
                        self.arbiter.enqueue(
                            stop_req,
                            effective_mode,
                            now,
                            &mut || {
                                let id = next_id;
                                next_id = next_id.wrapping_add(1).max(1);
                                id
                            },
                            ctx.actions,
                        );
                    }
                    self.next_local_req_id = next_id;
                }

                self.sync_runtime_core_state(now, ctx.actions);
            }
        }
    }

    fn on_uplink_mode_changed(&mut self, mode: UplinkMode, ctx: &mut ExtensionContext<'_>) {
        let now = Instant::now();
        if mode == UplinkMode::ReadOnly {
            warn!("uplink mode reverted to ReadOnly; aborting auto-interactive writes & resetting leases");
            self.query_interactive_refs.clear();
            self.dispatcher.abort_all(
                DispatchOutcome::AbortedSafety,
                "UPLINK_READONLY",
                self.store.rev(),
                ctx.actions,
            );
        }
        if self.arbiter.on_uplink_mode_changed(mode, ctx.actions) {
            self.sync_runtime_core_state(now, ctx.actions);
        }
    }

    fn on_tick(&mut self, ctx: &mut ExtensionContext<'_>) {
        let now = Instant::now();
        let mut next_id = self.next_local_req_id;
        let lock_changed = self.arbiter.on_tick(
            now,
            ctx.uplink_mode,
            &mut || {
                let id = next_id;
                next_id = next_id.wrapping_add(1).max(1);
                id
            },
            ctx.actions,
        );
        self.next_local_req_id = next_id;

        if lock_changed {
            self.sync_runtime_core_state(now, ctx.actions);
        }
        let mut next_id = self.next_local_req_id;
        self.dispatcher.on_tick(
            &self.store,
            now,
            ctx.uplink_mode,
            self.arbiter.is_busy(),
            &mut || {
                let id = next_id;
                next_id = next_id.wrapping_add(1).max(1);
                id
            },
            ctx.actions,
        );
        self.next_local_req_id = next_id;
        self.subs.flush_due(&self.store, now, ctx.actions);
    }
}

fn actions_from_ctx<'a>(ctx: &'a mut ExtensionContext<'_>) -> &'a mut Vec<ExtensionAction> {
    ctx.actions
}

fn effective_uplink_mode(base: UplinkMode, actions: &[ExtensionAction]) -> UplinkMode {
    let mut mode = base;
    for action in actions {
        if let ExtensionAction::LocalControl { action } = action {
            match action {
                wb_types::ipc::ControlAction::SetInteractive => mode = UplinkMode::Interactive,
                wb_types::ipc::ControlAction::SetReadonly => mode = UplinkMode::ReadOnly,
                _ => {}
            }
        }
    }
    mode
}

fn send_ok<T: Serialize>(
    actions: &mut Vec<ExtensionAction>,
    client_id: u64,
    client_req_id: u64,
    body: &T,
) {
    let payload = rmp_serde::to_vec_named(body).unwrap_or_default();
    actions.push(ExtensionAction::SendExtResp {
        client_id,
        client_req_id,
        ok: true,
        error_code: None,
        error: None,
        payload,
    });
}

fn send_err(
    actions: &mut Vec<ExtensionAction>,
    client_id: u64,
    client_req_id: u64,
    code: DomainErrorCode,
    message: impl Into<String>,
) {
    let err = DomainError::new(code, message);
    actions.push(ExtensionAction::SendExtResp {
        client_id,
        client_req_id,
        ok: false,
        error_code: Some(err.code.as_str().to_string()),
        error: Some(err.message),
        payload: Vec::new(),
    });
}
