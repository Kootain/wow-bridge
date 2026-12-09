//! Shared query cache with TTL, Singleflight request coalescing, and event-driven invalidation.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::Value;
use wd_types::CacheMetrics;

/// A client waiting on an in-flight `LocalQuery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueryWaiter {
    pub client_id: u64,
    pub client_req_id: u64,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    data: Value,
    stored_at: Instant,
}

#[derive(Debug, Clone)]
struct InFlightQuery {
    cache_key: String,
    waiters: Vec<QueryWaiter>,
    started_at: Instant,
}

/// Canonical deterministic cache key for a `(domain, method, params)` query.
pub fn build_cache_key(domain: &str, method: &str, params: &Value) -> String {
    match (domain, method) {
        ("core", "apps.list") => "core:apps.list".to_string(),
        ("core", "domains.catalog") => "core:domains.catalog".to_string(),
        ("inventory", "bags.snapshot") => "inventory:bags.snapshot".to_string(),
        ("inventory", "equipment.snapshot") => "inventory:equipment.snapshot".to_string(),
        ("inventory", "bank.snapshot") => {
            let scope = params
                .get("scope")
                .and_then(Value::as_str)
                .unwrap_or("character");
            format!("inventory:bank.snapshot:{scope}")
        }
        _ => {
            let canon = canonical_json(params);
            if canon == "{}" || canon == "null" {
                format!("{domain}:{method}")
            } else {
                format!("{domain}:{method}:{canon}")
            }
        }
    }
}

/// Default TTL in milliseconds for known domain read queries (Spec §6).
pub fn default_ttl_ms(domain: &str, method: &str) -> u64 {
    match (domain, method) {
        ("core", "apps.list") => 3_000,
        ("core", "domains.catalog") => 5_000,
        ("inventory", "bags.snapshot") => 30_000,
        ("inventory", "bags.item_count") => 30_000,
        ("inventory", "bank.snapshot") => 30_000,
        ("inventory", "equipment.snapshot") => 60_000,
        ("inventory", "currencies.list") => 15_000,
        ("character", "profile.snapshot") => 60_000,
        ("character", "spellbook.snapshot") => 60_000,
        ("character", "spell.resolve_names") => 300_000,
        ("character", "actionbars.snapshot") => 30_000,
        ("combat", "meter.sessions") => 1_000,
        ("combat", "meter.session") => 5_000,
        ("combat", "meter.source") => 5_000,
        ("combat", "meter.summary") => 5_000,
        ("social", "group.members") => 5_000,
        _ => 5_000,
    }
}

fn canonical_json(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = String::from("{");
            for (idx, k) in keys.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                let key_json = serde_json::to_string(k).unwrap_or_default();
                out.push_str(&key_json);
                out.push(':');
                out.push_str(&canonical_json(&map[*k]));
            }
            out.push('}');
            out
        }
        Value::Array(items) => {
            let mut out = String::from("[");
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&canonical_json(item));
            }
            out.push(']');
            out
        }
        other => serde_json::to_string(other).unwrap_or_else(|_| "null".to_string()),
    }
}

/// Shared cross-client cache with Singleflight coalescing and event-driven invalidation.
#[derive(Debug, Default)]
pub struct SharedQueryCache {
    entries: HashMap<String, CacheEntry>,
    inflight_by_key: HashMap<String, InFlightQuery>,
    key_by_local_req: HashMap<u64, String>,
    hits: u64,
    misses: u64,
    coalesced: u64,
    invalidations: u64,
}

impl SharedQueryCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Look up a fresh cached value within `max_age`.
    pub fn lookup(&mut self, key: &str, max_age: Duration, now: Instant) -> Option<(Value, u64)> {
        if let Some(entry) = self.entries.get(key) {
            let age = now.saturating_duration_since(entry.stored_at);
            if age <= max_age {
                self.hits += 1;
                return Some((entry.data.clone(), age.as_millis() as u64));
            }
        }
        self.misses += 1;
        None
    }

    /// Look up without mutating miss counter (used for `cache_only` miss or peek).
    pub fn lookup_cache_only(
        &mut self,
        key: &str,
        max_age: Duration,
        now: Instant,
    ) -> Option<(Value, u64)> {
        self.lookup(key, max_age, now)
    }

    /// If an identical query is already in-flight to WoW, attach `waiter` and return `true`
    /// so no duplicate `LocalQuery` is emitted (Singleflight).
    pub fn try_coalesce(&mut self, key: &str, waiter: QueryWaiter) -> bool {
        if let Some(inflight) = self.inflight_by_key.get_mut(key) {
            inflight.waiters.push(waiter);
            self.coalesced += 1;
            return true;
        }
        false
    }

    /// Register a newly issued `LocalQuery` for Singleflight tracking.
    pub fn register_inflight(
        &mut self,
        local_req_id: u64,
        key: String,
        waiter: QueryWaiter,
        now: Instant,
    ) {
        self.key_by_local_req.insert(local_req_id, key.clone());
        self.inflight_by_key.insert(
            key.clone(),
            InFlightQuery {
                cache_key: key,
                waiters: vec![waiter],
                started_at: now,
            },
        );
    }

    /// Complete an in-flight `LocalQuery`, optionally caching `data` if successful,
    /// and returning all coalesced waiters plus total elapsed duration.
    pub fn complete_inflight(
        &mut self,
        local_req_id: u64,
        cache_value: Option<Value>,
        now: Instant,
    ) -> Option<(Vec<QueryWaiter>, Duration)> {
        let key = self.key_by_local_req.remove(&local_req_id)?;
        let inflight = self.inflight_by_key.remove(&key)?;
        if let Some(data) = cache_value {
            self.entries.insert(
                inflight.cache_key,
                CacheEntry {
                    data,
                    stored_at: now,
                },
            );
        }
        let elapsed = now.saturating_duration_since(inflight.started_at);
        Some((inflight.waiters, elapsed))
    }

    /// Remove all pending waiters belonging to a disconnected client.
    pub fn remove_client(&mut self, client_id: u64) {
        for inflight in self.inflight_by_key.values_mut() {
            inflight.waiters.retain(|w| w.client_id != client_id);
        }
    }

    /// Invalidate inventory snapshots triggered by `inventory.changed` or write actions.
    pub fn invalidate_inventory(&mut self, source: Option<&str>) {
        let before = self.entries.len();
        self.entries.retain(|k, _| {
            let is_inv_bags = k == "inventory:bags.snapshot"
                || k.starts_with("inventory:bags.item_count")
                || k.starts_with("inventory:bank.snapshot")
                || k == "inventory:equipment.snapshot";
            let is_currency = source == Some("currency") && k.starts_with("inventory:currencies.list");
            !(is_inv_bags || is_currency)
        });
        let removed = before.saturating_sub(self.entries.len()) as u64;
        self.invalidations += removed.max(1);
    }

    /// Invalidate `character` snapshots triggered by `profile.changed`, `spellbook.changed`,
    /// or `actionbars.changed`.
    pub fn invalidate_character(&mut self, scope: Option<&str>) {
        let before = self.entries.len();
        self.entries.retain(|k, _| match scope {
            Some("profile") => !k.starts_with("character:profile.snapshot"),
            Some("spellbook") => !k.starts_with("character:spellbook.snapshot"),
            Some("actionbars") => !k.starts_with("character:actionbars.snapshot"),
            _ => !k.starts_with("character:"),
        });
        let removed = before.saturating_sub(self.entries.len()) as u64;
        self.invalidations += removed.max(1);
    }

    /// Invalidate `core:apps.list` and `core:domains.catalog`.
    pub fn invalidate_core_registry(&mut self) {
        let mut removed = 0u64;
        if self.entries.remove("core:apps.list").is_some() {
            removed += 1;
        }
        if self.entries.remove("core:domains.catalog").is_some() {
            removed += 1;
        }
        self.invalidations += removed;
    }

    /// Invalidate `combat:meter.*` snapshots when combat transitions or meter resets/updates.
    pub fn invalidate_combat_meter(&mut self) {
        let before = self.entries.len();
        self.entries
            .retain(|k, _| !k.starts_with("combat:meter."));
        let removed = before.saturating_sub(self.entries.len()) as u64;
        if removed > 0 {
            self.invalidations += removed;
        }
    }

    /// Invalidate `social:group.*` snapshots when party/raid roster or icons change.
    pub fn invalidate_social(&mut self) {
        let before = self.entries.len();
        self.entries.retain(|k, _| !k.starts_with("social:"));
        let removed = before.saturating_sub(self.entries.len()) as u64;
        if removed > 0 {
            self.invalidations += removed;
        }
    }

    /// Clear all cached entries (called on `/reload` epoch transition).
    pub fn invalidate_all(&mut self) {
        let count = self.entries.len() as u64;
        self.entries.clear();
        self.invalidations += count;
    }

    /// Check if `local_req_id` belongs to an in-flight query managed by this cache.
    pub fn contains_inflight(&self, local_req_id: u64) -> bool {
        self.key_by_local_req.contains_key(&local_req_id)
    }

    /// Return all in-flight entries (for cleanup on epoch change).
    pub fn drain_inflight(&mut self) -> Vec<Vec<QueryWaiter>> {
        self.key_by_local_req.clear();
        self.inflight_by_key
            .drain()
            .map(|(_, q)| q.waiters)
            .collect()
    }

    pub fn metrics(&self) -> CacheMetrics {
        CacheMetrics {
            hits: self.hits,
            misses: self.misses,
            coalesced: self.coalesced,
            invalidations: self.invalidations,
            entries: self.entries.len(),
        }
    }
}
