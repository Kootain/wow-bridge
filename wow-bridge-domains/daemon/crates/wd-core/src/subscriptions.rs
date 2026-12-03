//! Per-client High-Level domain subscription management, delta conflation, and event fanout.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use wb_daemon::ExtensionAction;
use wd_types::{
    DomainError, DomainErrorCode, DomainEventEnvelope, CHANNEL_DOMAIN_DELTA, CHANNEL_DOMAIN_EVENT,
    CHANNEL_DOMAIN_SNAPSHOT,
};

use crate::store::{CapMask, DomainStore, StoreDelta};

#[derive(Debug, Clone)]
struct ClientSubscription {
    selectors: BTreeSet<String>,
    cap_mask: CapMask,
    include_events: bool,
    min_interval: Duration,
    last_pushed_at: Option<Instant>,
    pending_changed: CapMask,
    pending_removed: CapMask,
}

impl ClientSubscription {
    fn rebuild_mask(&mut self) {
        let mut mask = CapMask::EMPTY;
        for sel in &self.selectors {
            if let Some(bits) = CapMask::from_selector(sel) {
                mask.insert(bits);
            }
        }
        self.cap_mask = mask;
    }

    fn matches_event(&self, domain: &str, capability: &str) -> bool {
        if !self.include_events {
            return false;
        }
        if self.selectors.contains("*") || self.selectors.contains(domain) {
            return true;
        }
        let full = format!("{domain}.{capability}");
        self.selectors.contains(&full)
    }
}

/// Manages `domain.subscribe` / `domain.unsubscribe` state and delivers conflated
/// `domain.snapshot`, `domain.delta`, and ordered `domain.event` frames.
#[derive(Debug, Default)]
pub struct SubscriptionManager {
    subs: BTreeMap<u64, ClientSubscription>,
}

impl SubscriptionManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Subscribe (or replace subscription for) `client_id` and immediately unicast
    /// a `domain.snapshot` matching the requested scope.
    pub fn subscribe(
        &mut self,
        client_id: u64,
        domains: &[String],
        include_events: bool,
        push_min_interval_ms: u64,
        store: &DomainStore,
        now: Instant,
    ) -> Result<(Vec<String>, ExtensionAction), DomainError> {
        let mut selectors = BTreeSet::new();
        for raw in domains {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if CapMask::from_selector(trimmed).is_none() {
                return Err(DomainError::new(
                    DomainErrorCode::InvalidParams,
                    format!("unknown domain or capability selector '{trimmed}'"),
                ));
            }
            selectors.insert(trimmed.to_string());
        }

        let mut sub = ClientSubscription {
            selectors,
            cap_mask: CapMask::EMPTY,
            include_events,
            min_interval: Duration::from_millis(push_min_interval_ms),
            last_pushed_at: Some(now),
            pending_changed: CapMask::EMPTY,
            pending_removed: CapMask::EMPTY,
        };
        sub.rebuild_mask();

        let subscribed: Vec<String> = sub.selectors.iter().cloned().collect();
        let snap = store.build_snapshot(sub.cap_mask);
        let snap_bytes = rmp_serde::to_vec_named(&snap).unwrap_or_default();
        let snap_action = ExtensionAction::SendExtEvent {
            client_id,
            channel: CHANNEL_DOMAIN_SNAPSHOT.to_string(),
            rev: store.rev(),
            payload: snap_bytes,
        };

        self.subs.insert(client_id, sub);
        Ok((subscribed, snap_action))
    }

    /// Remove specific selectors (or all if `domains` is empty) for `client_id`.
    pub fn unsubscribe(&mut self, client_id: u64, domains: &[String]) -> Vec<String> {
        if domains.is_empty() {
            self.subs.remove(&client_id);
            return Vec::new();
        }
        let Some(sub) = self.subs.get_mut(&client_id) else {
            return Vec::new();
        };
        for raw in domains {
            sub.selectors.remove(raw.trim());
        }
        if sub.selectors.is_empty() {
            self.subs.remove(&client_id);
            return Vec::new();
        }
        sub.rebuild_mask();
        sub.pending_changed = sub.pending_changed.intersection(sub.cap_mask);
        sub.pending_removed = sub.pending_removed.intersection(sub.cap_mask);
        sub.selectors.iter().cloned().collect()
    }

    /// Remove all subscription state for a disconnected client.
    pub fn remove_client(&mut self, client_id: u64) {
        self.subs.remove(&client_id);
    }

    /// Return the subscribed selectors for `client_id` (used by `ClientTracker`).
    pub fn subscribed_domains(&self, client_id: u64) -> Vec<String> {
        self.subs
            .get(&client_id)
            .map(|s| s.selectors.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Broadcast a `StoreDelta` to all matching subscribers, honoring `push_min_interval_ms` conflation.
    pub fn publish_delta(
        &mut self,
        delta: StoreDelta,
        store: &DomainStore,
        now: Instant,
        actions: &mut Vec<ExtensionAction>,
    ) {
        if delta.is_empty() {
            return;
        }
        for (&client_id, sub) in &mut self.subs {
            let c = delta.changed.intersection(sub.cap_mask);
            let r = delta.removed.intersection(sub.cap_mask);
            if c.is_empty() && r.is_empty() {
                continue;
            }
            sub.pending_changed.insert(c);
            sub.pending_removed.remove(c);
            sub.pending_removed.insert(r);
            sub.pending_changed.remove(r);

            let due = sub.min_interval.is_zero()
                || sub
                    .last_pushed_at
                    .is_none_or(|t| now.saturating_duration_since(t) >= sub.min_interval);
            if due {
                flush_client_delta(client_id, sub, store, now, actions);
            }
        }
    }

    /// Flush any conflated deltas whose `push_min_interval_ms` window has now elapsed.
    pub fn flush_due(
        &mut self,
        store: &DomainStore,
        now: Instant,
        actions: &mut Vec<ExtensionAction>,
    ) {
        for (&client_id, sub) in &mut self.subs {
            if sub.pending_changed.is_empty() && sub.pending_removed.is_empty() {
                continue;
            }
            let due = sub.min_interval.is_zero()
                || sub
                    .last_pushed_at
                    .is_none_or(|t| now.saturating_duration_since(t) >= sub.min_interval);
            if due {
                flush_client_delta(client_id, sub, store, now, actions);
            }
        }
    }

    /// Push a fresh aligned `domain.snapshot` to all subscribers after `/reload` epoch change.
    pub fn broadcast_epoch_snapshots(
        &mut self,
        store: &DomainStore,
        now: Instant,
        actions: &mut Vec<ExtensionAction>,
    ) {
        for (&client_id, sub) in &mut self.subs {
            sub.pending_changed = CapMask::EMPTY;
            sub.pending_removed = CapMask::EMPTY;
            sub.last_pushed_at = Some(now);
            let snap = store.build_snapshot(sub.cap_mask);
            let payload = rmp_serde::to_vec_named(&snap).unwrap_or_default();
            actions.push(ExtensionAction::SendExtEvent {
                client_id,
                channel: CHANNEL_DOMAIN_SNAPSHOT.to_string(),
                rev: store.rev(),
                payload,
            });
        }
    }

    /// Fan out an ordered `domain.event` (never conflated) to matching subscribers.
    pub fn publish_event(
        &self,
        envelope: &DomainEventEnvelope,
        rev: u64,
        actions: &mut Vec<ExtensionAction>,
    ) {
        let mut encoded: Option<Vec<u8>> = None;
        for (&client_id, sub) in &self.subs {
            if !sub.matches_event(&envelope.domain, &envelope.capability) {
                continue;
            }
            let bytes = encoded
                .get_or_insert_with(|| rmp_serde::to_vec_named(envelope).unwrap_or_default());
            actions.push(ExtensionAction::SendExtEvent {
                client_id,
                channel: CHANNEL_DOMAIN_EVENT.to_string(),
                rev,
                payload: bytes.clone(),
            });
        }
    }
}

fn flush_client_delta(
    client_id: u64,
    sub: &mut ClientSubscription,
    store: &DomainStore,
    now: Instant,
    actions: &mut Vec<ExtensionAction>,
) {
    let changed = sub.pending_changed;
    let removed = sub.pending_removed;
    sub.pending_changed = CapMask::EMPTY;
    sub.pending_removed = CapMask::EMPTY;
    if let Some(delta_payload) = store.build_delta(sub.cap_mask, changed, removed) {
        sub.last_pushed_at = Some(now);
        let payload = rmp_serde::to_vec_named(&delta_payload).unwrap_or_default();
        actions.push(ExtensionAction::SendExtEvent {
            client_id,
            channel: CHANNEL_DOMAIN_DELTA.to_string(),
            rev: store.rev(),
            payload,
        });
    }
}
