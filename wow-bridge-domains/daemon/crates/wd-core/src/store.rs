//! Single source of truth for all decoded Layer 2 domain states, versioning, and diff generation.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use wb_proto::minipack;
use wb_types::ipc::{GlyphModuleState, StateSlotEntry};
use wb_types::proto::CodecKind;
use wd_types::{
    AppSummary, AuctionStateSection, AuctionStatusState, AurasState, CastingState,
    CombatLogEntryEvent, CombatLogState, CombatStateSection, CooldownsState, CoreStateSection,
    DomainError, DomainErrorCode, DomainStatePayload, ExternalClientInfo, HubState,
    InventoryStateSection, MeterState, NavState, SummaryState, VitalsState, WorldStateSection,
    WriteLockStatus, ZoneState,
};

use crate::decoder::auction::decode_auction_status;
use crate::decoder::combat::{
    decode_auras, decode_casting, decode_combat_log_state, decode_cooldowns, decode_log_filter,
    decode_meter_state, decode_vitals, decode_vitals_meta, extract_combat_log_entries,
    LogFilterMeta, VitalsMeta,
};
use crate::decoder::core::{
    decode_apps_map, decode_hub_base, decode_legacy_caps, decode_registry_stream, merge_hub_state,
    DecodedHubBase, DecodedRegistry,
};
use crate::decoder::inventory::decode_summary;
use crate::decoder::world::{decode_nav, decode_zone};

/// Bitmask of tracked state capabilities inside [`DomainStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CapMask(pub u32);

impl CapMask {
    pub const EMPTY: Self = Self(0);
    pub const CORE_HUB: Self = Self(1 << 0);
    pub const CORE_EXTERNAL_CLIENTS: Self = Self(1 << 1);
    pub const CORE_WRITE_LOCK: Self = Self(1 << 2);
    pub const COMBAT_VITALS: Self = Self(1 << 3);
    pub const COMBAT_AURAS: Self = Self(1 << 4);
    pub const COMBAT_CASTING: Self = Self(1 << 5);
    pub const COMBAT_COOLDOWNS: Self = Self(1 << 6);
    pub const WORLD_ZONE: Self = Self(1 << 7);
    pub const WORLD_NAV: Self = Self(1 << 8);
    pub const INVENTORY_SUMMARY: Self = Self(1 << 9);
    pub const AUCTION_STATUS: Self = Self(1 << 10);
    pub const COMBAT_LOG: Self = Self(1 << 11);
    pub const COMBAT_METER: Self = Self(1 << 12);

    pub const CORE_ALL: Self = Self(
        Self::CORE_HUB.0 | Self::CORE_EXTERNAL_CLIENTS.0 | Self::CORE_WRITE_LOCK.0,
    );
    pub const COMBAT_ALL: Self = Self(
        Self::COMBAT_VITALS.0
            | Self::COMBAT_AURAS.0
            | Self::COMBAT_CASTING.0
            | Self::COMBAT_COOLDOWNS.0
            | Self::COMBAT_LOG.0
            | Self::COMBAT_METER.0,
    );
    pub const WORLD_ALL: Self = Self(Self::WORLD_ZONE.0 | Self::WORLD_NAV.0);
    pub const INVENTORY_ALL: Self = Self(Self::INVENTORY_SUMMARY.0);
    pub const AUCTION_ALL: Self = Self(Self::AUCTION_STATUS.0);
    pub const ALL: Self = Self(
        Self::CORE_ALL.0
            | Self::COMBAT_ALL.0
            | Self::WORLD_ALL.0
            | Self::INVENTORY_ALL.0
            | Self::AUCTION_ALL.0,
    );

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    /// Map a domain or capability selector (e.g. `"*"`, `"combat"`, `"combat.vitals"`) to its mask.
    pub fn from_selector(sel: &str) -> Option<Self> {
        match sel.trim() {
            "*" => Some(Self::ALL),
            "core" => Some(Self::CORE_ALL),
            "core.registry" | "core.hub" => Some(Self::CORE_HUB),
            "core.external_clients" => Some(Self::CORE_EXTERNAL_CLIENTS),
            "core.write_lock" => Some(Self::CORE_WRITE_LOCK),
            "combat" => Some(Self::COMBAT_ALL),
            "combat.vitals" => Some(Self::COMBAT_VITALS),
            "combat.auras" => Some(Self::COMBAT_AURAS),
            "combat.casting" => Some(Self::COMBAT_CASTING),
            "combat.cooldowns" => Some(Self::COMBAT_COOLDOWNS),
            "combat.log" => Some(Self::COMBAT_LOG),
            "combat.meter" => Some(Self::COMBAT_METER),
            "combat.events" | "combat.dispatch" => Some(Self::EMPTY),
            "character" | "character.profile" | "character.spellbook" | "character.actionbars" => {
                Some(Self::EMPTY)
            }
            "world" => Some(Self::WORLD_ALL),
            "world.zone" => Some(Self::WORLD_ZONE),
            "world.nav" => Some(Self::WORLD_NAV),
            "inventory" => Some(Self::INVENTORY_ALL),
            "inventory.summary" => Some(Self::INVENTORY_SUMMARY),
            "inventory.items" | "inventory.loot" | "inventory.actions" => Some(Self::EMPTY),
            "auction" => Some(Self::AUCTION_ALL),
            "auction.status" | "auction.read" => Some(Self::AUCTION_STATUS),
            "auction.trade" => Some(Self::EMPTY),
            _ => None,
        }
    }

    /// Convert set bits to canonical `"domain.capability"` names (used in `DomainStatePayload::removed`).
    pub fn to_cap_names(self) -> Vec<String> {
        const TABLE: &[(CapMask, &str)] = &[
            (CapMask::CORE_HUB, "core.hub"),
            (CapMask::CORE_EXTERNAL_CLIENTS, "core.external_clients"),
            (CapMask::CORE_WRITE_LOCK, "core.write_lock"),
            (CapMask::COMBAT_VITALS, "combat.vitals"),
            (CapMask::COMBAT_AURAS, "combat.auras"),
            (CapMask::COMBAT_CASTING, "combat.casting"),
            (CapMask::COMBAT_COOLDOWNS, "combat.cooldowns"),
            (CapMask::COMBAT_LOG, "combat.log"),
            (CapMask::COMBAT_METER, "combat.meter"),
            (CapMask::WORLD_ZONE, "world.zone"),
            (CapMask::WORLD_NAV, "world.nav"),
            (CapMask::INVENTORY_SUMMARY, "inventory.summary"),
            (CapMask::AUCTION_STATUS, "auction.status"),
        ];
        TABLE
            .iter()
            .filter_map(|&(bit, name)| self.contains(bit).then(|| name.to_string()))
            .collect()
    }
}

/// Summary of state changes produced by a single mutation on [`DomainStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StoreDelta {
    pub changed: CapMask,
    pub removed: CapMask,
    pub registry_changed: bool,
}

impl StoreDelta {
    pub const fn is_empty(self) -> bool {
        self.changed.is_empty() && self.removed.is_empty()
    }

    pub fn merge(&mut self, other: Self) {
        // If a capability was removed and later updated in the same batch, `changed` wins.
        self.changed.insert(other.changed);
        self.removed.remove(other.changed);
        self.removed.insert(other.removed);
        self.changed.remove(other.removed);
        self.registry_changed |= other.registry_changed;
    }
}

pub fn now_unix_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// Authoritative in-process store for all decoded Layer 2 domain states.
#[derive(Debug, Default)]
pub struct DomainStore {
    epoch_id: u64,
    rev: u64,
    updated_at_ns: u64,

    // Composite inputs for `core.hub`
    hub_base: Option<DecodedHubBase>,
    registry_stream: Option<DecodedRegistry>,
    legacy_caps: Option<(Vec<String>, Vec<String>)>,
    legacy_apps: Option<BTreeMap<String, AppSummary>>,

    // Composite inputs for Glyph-backed combat capabilities
    vitals_meta: Option<VitalsMeta>,
    log_filter: Option<LogFilterMeta>,
    combat_log_last_seq: u64,
    pending_combat_log_events: Vec<CombatLogEntryEvent>,
    glyph_available: bool,
    glyph_modules: BTreeMap<String, GlyphModuleState>,

    // Materialized domain states
    pub hub: Option<HubState>,
    pub external_clients: Vec<ExternalClientInfo>,
    pub write_lock: WriteLockStatus,
    pub vitals: Option<VitalsState>,
    pub auras: Option<AurasState>,
    pub casting: Option<CastingState>,
    pub cooldowns: Option<CooldownsState>,
    pub log: Option<CombatLogState>,
    pub meter: Option<MeterState>,
    pub zone: Option<ZoneState>,
    pub nav: Option<NavState>,
    pub summary: Option<SummaryState>,
    pub auction_status: Option<AuctionStatusState>,
}

impl DomainStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn epoch_id(&self) -> u64 {
        self.epoch_id
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn updated_at_ns(&self) -> u64 {
        self.updated_at_ns
    }

    pub fn set_epoch_id(&mut self, epoch_id: u64) {
        self.epoch_id = epoch_id;
    }

    fn bump_rev(&mut self) {
        self.rev += 1;
        self.updated_at_ns = now_unix_ns();
    }

    /// Reset all WoW-originated domain state on `/reload` epoch change while preserving
    /// daemon-local external client and write-lock metadata.
    pub fn on_epoch_changed(&mut self) -> StoreDelta {
        let mut removed = CapMask::EMPTY;
        if self.hub.take().is_some() {
            removed.insert(CapMask::CORE_HUB);
        }
        if self.vitals.take().is_some() {
            removed.insert(CapMask::COMBAT_VITALS);
        }
        if self.auras.take().is_some() {
            removed.insert(CapMask::COMBAT_AURAS);
        }
        if self.casting.take().is_some() {
            removed.insert(CapMask::COMBAT_CASTING);
        }
        if self.cooldowns.take().is_some() {
            removed.insert(CapMask::COMBAT_COOLDOWNS);
        }
        if self.log.take().is_some() {
            removed.insert(CapMask::COMBAT_LOG);
        }
        if self.meter.take().is_some() {
            removed.insert(CapMask::COMBAT_METER);
        }
        if self.zone.take().is_some() {
            removed.insert(CapMask::WORLD_ZONE);
        }
        if self.nav.take().is_some() {
            removed.insert(CapMask::WORLD_NAV);
        }
        if self.summary.take().is_some() {
            removed.insert(CapMask::INVENTORY_SUMMARY);
        }
        if self.auction_status.take().is_some() {
            removed.insert(CapMask::AUCTION_STATUS);
        }

        self.hub_base = None;
        self.registry_stream = None;
        self.legacy_caps = None;
        self.legacy_apps = None;
        self.vitals_meta = None;
        self.log_filter = None;
        self.combat_log_last_seq = 0;
        self.pending_combat_log_events.clear();
        self.glyph_available = false;
        self.glyph_modules.clear();

        self.epoch_id = self.epoch_id.saturating_add(1);
        self.bump_rev();

        StoreDelta {
            changed: CapMask::EMPTY,
            removed,
            registry_changed: true,
        }
    }

    /// Apply a decoded `ServerMsg::StateFrame` slot list.
    pub fn apply_state_slots(&mut self, slots: &[StateSlotEntry]) -> StoreDelta {
        let mut delta = StoreDelta::default();
        let mut recompute_hub = false;
        let mut recompute_vitals = false;
        let mut recompute_log = false;

        for slot in slots {
            // Safely ignore unresolved numeric namespaces before Manifest arrives.
            if !slot.ns.starts_with("domain.") || slot.codec != CodecKind::MiniPack {
                continue;
            }
            let Ok(val) = minipack::decode(&slot.payload) else {
                continue;
            };
            match (slot.ns.as_str(), slot.name.as_str()) {
                ("domain.core", "hub") => {
                    if let Some(base) = decode_hub_base(&val) {
                        if self.hub_base.as_ref() != Some(&base) {
                            self.hub_base = Some(base);
                            recompute_hub = true;
                        }
                    }
                }
                ("domain.core", "caps") => {
                    if let Some(caps) = decode_legacy_caps(&val) {
                        if self.legacy_caps.as_ref() != Some(&caps) {
                            self.legacy_caps = Some(caps);
                            recompute_hub = true;
                            delta.registry_changed = true;
                        }
                    }
                }
                ("domain.core", "apps") => {
                    let apps = decode_apps_map(&val);
                    if self.legacy_apps.as_ref() != Some(&apps) {
                        self.legacy_apps = Some(apps);
                        recompute_hub = true;
                        delta.registry_changed = true;
                    }
                }
                ("domain.combat", "vitals_meta") => {
                    if let Some(meta) = decode_vitals_meta(&val) {
                        if self.vitals_meta.as_ref() != Some(&meta) {
                            self.vitals_meta = Some(meta);
                            recompute_vitals = true;
                        }
                    }
                }
                ("domain.combat", "casting") => {
                    if let Some(next) = decode_casting(&val) {
                        if self.casting.as_ref() != Some(&next) {
                            self.casting = Some(next);
                            delta.changed.insert(CapMask::COMBAT_CASTING);
                        }
                    }
                }
                ("domain.combat", "log_filter") => {
                    if let Some(meta) = decode_log_filter(&val) {
                        if self.log_filter.as_ref() != Some(&meta) {
                            self.log_filter = Some(meta);
                            recompute_log = true;
                        }
                    }
                }
                ("domain.combat", "meter") => {
                    if let Some(next) = decode_meter_state(&val) {
                        if self.meter.as_ref() != Some(&next) {
                            self.meter = Some(next);
                            delta.changed.insert(CapMask::COMBAT_METER);
                        }
                    }
                }
                ("domain.world", "zone") => {
                    if let Some(next) = decode_zone(&val) {
                        if self.zone.as_ref() != Some(&next) {
                            self.zone = Some(next);
                            delta.changed.insert(CapMask::WORLD_ZONE);
                        }
                    }
                }
                ("domain.world", "nav") => {
                    if let Some(next) = decode_nav(&val) {
                        if self.nav.as_ref() != Some(&next) {
                            self.nav = Some(next);
                            delta.changed.insert(CapMask::WORLD_NAV);
                        }
                    }
                }
                ("domain.inventory", "summary") => {
                    if let Some(next) = decode_summary(&val) {
                        if self.summary.as_ref() != Some(&next) {
                            self.summary = Some(next);
                            delta.changed.insert(CapMask::INVENTORY_SUMMARY);
                        }
                    }
                }
                ("domain.auction", "status") => {
                    if let Some(next) = decode_auction_status(&val) {
                        if self.auction_status.as_ref() != Some(&next) {
                            self.auction_status = Some(next);
                            delta.changed.insert(CapMask::AUCTION_STATUS);
                        }
                    }
                }
                _ => {}
            }
        }

        if recompute_hub && self.recompute_hub() {
            delta.changed.insert(CapMask::CORE_HUB);
        }
        if recompute_vitals && self.recompute_vitals() {
            delta.changed.insert(CapMask::COMBAT_VITALS);
        }
        if recompute_log && self.recompute_log_state() {
            delta.changed.insert(CapMask::COMBAT_LOG);
        }

        if !delta.is_empty() {
            self.bump_rev();
        }
        delta
    }

    /// Apply a `ServerMsg::Stream` message (handles `domain.core` `"registry"`).
    pub fn apply_stream(&mut self, ns: &str, name: &str, codec: CodecKind, payload: &[u8]) -> StoreDelta {
        let mut delta = StoreDelta::default();
        if ns != "domain.core" || name != "registry" || codec != CodecKind::MiniPack {
            return delta;
        }
        let Ok(val) = minipack::decode(payload) else {
            return delta;
        };
        if let Some(reg) = decode_registry_stream(&val) {
            if self.registry_stream.as_ref() != Some(&reg) {
                self.registry_stream = Some(reg);
                delta.registry_changed = true;
                if self.recompute_hub() {
                    delta.changed.insert(CapMask::CORE_HUB);
                }
            }
        }
        if !delta.is_empty() {
            self.bump_rev();
        }
        delta
    }

    /// Apply a full `ServerMsg::GlyphSnapshot`.
    pub fn apply_glyph_snapshot(
        &mut self,
        available: bool,
        modules: &BTreeMap<String, GlyphModuleState>,
    ) -> StoreDelta {
        self.glyph_available = available;
        self.glyph_modules = modules.clone();
        self.recompute_glyph_backed()
    }

    /// Apply an incremental `ServerMsg::GlyphDelta`.
    pub fn apply_glyph_delta(
        &mut self,
        available: bool,
        updated: &BTreeMap<String, GlyphModuleState>,
        removed: &[String],
    ) -> StoreDelta {
        self.glyph_available = available;
        for (k, v) in updated {
            self.glyph_modules.insert(k.clone(), v.clone());
        }
        for k in removed {
            self.glyph_modules.remove(k);
        }
        self.recompute_glyph_backed()
    }

    fn recompute_hub(&mut self) -> bool {
        let next = merge_hub_state(
            self.hub_base.as_ref(),
            self.registry_stream.as_ref(),
            self.legacy_caps.as_ref(),
            self.legacy_apps.as_ref(),
        );
        if self.hub != next {
            self.hub = next;
            true
        } else {
            false
        }
    }

    fn recompute_vitals(&mut self) -> bool {
        let mod_v = self.glyph_modules.get("dom_v");
        if self.vitals_meta.is_none() && mod_v.is_none() && self.vitals.is_none() {
            return false;
        }
        let next = Some(decode_vitals(
            self.vitals_meta.as_ref(),
            self.glyph_available,
            mod_v,
        ));
        if self.vitals != next {
            self.vitals = next;
            true
        } else {
            false
        }
    }

    /// Drain newly decoded ordered combat log entries produced by recent glyph updates.
    pub fn drain_combat_log_events(&mut self) -> Vec<CombatLogEntryEvent> {
        std::mem::take(&mut self.pending_combat_log_events)
    }

    fn recompute_log_state(&mut self) -> bool {
        let mod_clog = self.glyph_modules.get("dom_clog");
        if self.log_filter.is_none() && mod_clog.is_none() && self.log.is_none() {
            return false;
        }
        let next = Some(decode_combat_log_state(
            self.log_filter.as_ref(),
            self.glyph_available,
            mod_clog,
            self.combat_log_last_seq,
        ));
        if self.log != next {
            self.log = next;
            true
        } else {
            false
        }
    }

    fn recompute_glyph_backed(&mut self) -> StoreDelta {
        let mut delta = StoreDelta::default();

        if self.recompute_vitals() {
            delta.changed.insert(CapMask::COMBAT_VITALS);
        }

        let has_any_aura_mod = ["dom_pb", "dom_pd", "dom_tb", "dom_td", "dom_tdp"]
            .iter()
            .any(|k| self.glyph_modules.contains_key(*k));
        if has_any_aura_mod || self.auras.is_some() {
            let next_auras = Some(decode_auras(
                self.glyph_available,
                self.glyph_modules.get("dom_pb"),
                self.glyph_modules.get("dom_pd"),
                self.glyph_modules.get("dom_tb"),
                self.glyph_modules.get("dom_td"),
                self.glyph_modules.get("dom_tdp"),
            ));
            if self.auras != next_auras {
                self.auras = next_auras;
                delta.changed.insert(CapMask::COMBAT_AURAS);
            }
        }

        let mod_cd = self.glyph_modules.get("dom_cd");
        if mod_cd.is_some() || self.cooldowns.is_some() {
            let next_cd = Some(decode_cooldowns(self.glyph_available, mod_cd));
            if self.cooldowns != next_cd {
                self.cooldowns = next_cd;
                delta.changed.insert(CapMask::COMBAT_COOLDOWNS);
            }
        }

        let mod_clog = self.glyph_modules.get("dom_clog");
        if mod_clog.is_some() {
            let entries = extract_combat_log_entries(
                self.glyph_available,
                mod_clog,
                &mut self.combat_log_last_seq,
                now_unix_ns(),
            );
            if !entries.is_empty() {
                self.pending_combat_log_events.extend(entries);
            }
        }
        if self.recompute_log_state() {
            delta.changed.insert(CapMask::COMBAT_LOG);
        }

        if !delta.is_empty() {
            self.bump_rev();
        }
        delta
    }

    /// Update external client snapshot mirrored into `core.external_clients`.
    pub fn set_external_clients(&mut self, clients: Vec<ExternalClientInfo>) -> StoreDelta {
        if self.external_clients == clients {
            return StoreDelta::default();
        }
        self.external_clients = clients;
        self.bump_rev();
        StoreDelta {
            changed: CapMask::CORE_EXTERNAL_CLIENTS,
            removed: CapMask::EMPTY,
            registry_changed: false,
        }
    }

    /// Update write-lock snapshot mirrored into `core.write_lock`.
    pub fn set_write_lock(&mut self, status: WriteLockStatus) -> StoreDelta {
        if self.write_lock == status {
            return StoreDelta::default();
        }
        self.write_lock = status;
        self.bump_rev();
        StoreDelta {
            changed: CapMask::CORE_WRITE_LOCK,
            removed: CapMask::EMPTY,
            registry_changed: false,
        }
    }

    /// Build a full aligned snapshot payload filtered by `mask` (used on `domain.subscribe` and `/reload`).
    pub fn build_snapshot(&self, mask: CapMask) -> DomainStatePayload {
        self.build_payload(mask, CapMask::EMPTY)
    }

    /// Build an incremental delta payload for a subscriber. Returns `None` if nothing in `mask` changed.
    pub fn build_delta(
        &self,
        mask: CapMask,
        changed: CapMask,
        removed: CapMask,
    ) -> Option<DomainStatePayload> {
        let eff_changed = changed.intersection(mask);
        let eff_removed = removed.intersection(mask);
        if eff_changed.is_empty() && eff_removed.is_empty() {
            return None;
        }
        let payload = self.build_payload(eff_changed, eff_removed);
        payload.has_changes().then_some(payload)
    }

    fn build_payload(&self, include: CapMask, removed: CapMask) -> DomainStatePayload {
        let core_sec = CoreStateSection {
            hub: include
                .contains(CapMask::CORE_HUB)
                .then(|| self.hub.clone())
                .flatten(),
            external_clients: include
                .contains(CapMask::CORE_EXTERNAL_CLIENTS)
                .then(|| self.external_clients.clone()),
            write_lock: include
                .contains(CapMask::CORE_WRITE_LOCK)
                .then(|| self.write_lock.clone()),
        };

        let combat_sec = CombatStateSection {
            vitals: include
                .contains(CapMask::COMBAT_VITALS)
                .then(|| self.vitals.clone())
                .flatten(),
            auras: include
                .contains(CapMask::COMBAT_AURAS)
                .then(|| self.auras.clone())
                .flatten(),
            casting: include
                .contains(CapMask::COMBAT_CASTING)
                .then(|| self.casting.clone())
                .flatten(),
            cooldowns: include
                .contains(CapMask::COMBAT_COOLDOWNS)
                .then(|| self.cooldowns.clone())
                .flatten(),
            log: include
                .contains(CapMask::COMBAT_LOG)
                .then(|| self.log.clone())
                .flatten(),
            meter: include
                .contains(CapMask::COMBAT_METER)
                .then(|| self.meter.clone())
                .flatten(),
        };

        let world_sec = WorldStateSection {
            zone: include
                .contains(CapMask::WORLD_ZONE)
                .then(|| self.zone.clone())
                .flatten(),
            nav: include
                .contains(CapMask::WORLD_NAV)
                .then(|| self.nav.clone())
                .flatten(),
        };

        let inventory_sec = InventoryStateSection {
            summary: include
                .contains(CapMask::INVENTORY_SUMMARY)
                .then_some(self.summary)
                .flatten(),
        };

        let auction_sec = AuctionStateSection {
            status: include
                .contains(CapMask::AUCTION_STATUS)
                .then(|| self.auction_status.clone())
                .flatten(),
        };

        DomainStatePayload {
            epoch_id: self.epoch_id,
            rev: self.rev,
            updated_at_ns: self.updated_at_ns,
            core: (!core_sec.is_empty()).then_some(core_sec),
            combat: (!combat_sec.is_empty()).then_some(combat_sec),
            world: (!world_sec.is_empty()).then_some(world_sec),
            inventory: (!inventory_sec.is_empty()).then_some(inventory_sec),
            auction: (!auction_sec.is_empty()).then_some(auction_sec),
            removed: removed.to_cap_names(),
        }
    }

    /// Read in-memory domain state as JSON value (serves `domain.get(..., method = "state")`).
    pub fn read_state_value(&self, domain: &str, capability: &str) -> Result<Value, DomainError> {
        let to_val = |res: serde_json::Result<Value>| {
            res.map_err(|e| DomainError::new(DomainErrorCode::InternalError, e.to_string()))
        };
        match (domain, capability) {
            ("core", "hub" | "registry") => to_val(serde_json::to_value(&self.hub)),
            ("core", "external_clients") => to_val(serde_json::to_value(&self.external_clients)),
            ("core", "write_lock") => to_val(serde_json::to_value(&self.write_lock)),
            ("combat", "vitals") => to_val(serde_json::to_value(&self.vitals)),
            ("combat", "auras") => to_val(serde_json::to_value(&self.auras)),
            ("combat", "casting") => to_val(serde_json::to_value(&self.casting)),
            ("combat", "cooldowns") => to_val(serde_json::to_value(&self.cooldowns)),
            ("combat", "log") => to_val(serde_json::to_value(&self.log)),
            ("combat", "meter") => to_val(serde_json::to_value(&self.meter)),
            ("world", "zone") => to_val(serde_json::to_value(&self.zone)),
            ("world", "nav") => to_val(serde_json::to_value(&self.nav)),
            ("inventory", "summary") => to_val(serde_json::to_value(&self.summary)),
            ("auction", "status" | "read") => to_val(serde_json::to_value(&self.auction_status)),
            _ => Err(DomainError::new(
                DomainErrorCode::InvalidParams,
                format!("unknown state capability '{domain}.{capability}'"),
            )),
        }
    }

    /// Authoritative preflight dependency check matching Spec §5.2(4).
    pub fn check_capability_active(
        &self,
        domain: &str,
        capability: &str,
        core_control_exempt: bool,
    ) -> Result<(), DomainError> {
        let Some(hub) = self.hub.as_ref() else {
            return Err(DomainError::new(
                DomainErrorCode::CoreHubUnavailable,
                format!(
                    "cannot verify '{domain}.{capability}': domain.core hub is unavailable"
                ),
            ));
        };

        if core_control_exempt && domain == "core" {
            return Ok(());
        }

        if !hub.loaded_domains.iter().any(|d| d == domain) {
            return Err(DomainError::new(
                DomainErrorCode::DomainNotLoaded,
                format!(
                    "domain '{domain}' is not loaded in WoW (loaded_domains={:?})",
                    hub.loaded_domains
                ),
            ));
        }

        let cap_id = format!("{domain}.{capability}");
        if !hub.active_caps.iter().any(|c| c == &cap_id) {
            return Err(DomainError::new(
                DomainErrorCode::CapabilityNotActive,
                format!(
                    "capability '{cap_id}' is not active in WoW (active_caps={:?})",
                    hub.active_caps
                ),
            ));
        }

        Ok(())
    }
}
