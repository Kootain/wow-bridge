use serde::{Deserialize, Serialize};

fn default_neg_one_i32() -> i32 {
    -1
}

fn default_cooldown_kind() -> String {
    "spell".to_string()
}

/// HP & power readings for a single unit (`player`, `target`, or `focus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UnitVitals {
    pub hp: Option<i64>,
    pub hp_max: Option<i64>,
    pub power: Option<i64>,
    pub power_max: Option<i64>,
}

impl UnitVitals {
    pub fn hp_pct(&self) -> Option<f64> {
        let (hp, max) = (self.hp?, self.hp_max?);
        if max <= 0 {
            return None;
        }
        Some((hp as f64 / max as f64) * 100.0)
    }

    pub fn power_pct(&self) -> Option<f64> {
        let (pw, max) = (self.power?, self.power_max?);
        if max <= 0 {
            return None;
        }
        Some((pw as f64 / max as f64) * 100.0)
    }
}

/// Decoded `combat.vitals` state merging `State("vitals_meta")` and `GlyphModule("dom_v")`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VitalsState {
    pub combat: bool,
    pub player_dead: bool,
    pub target_exists: bool,
    pub target_dead: bool,
    pub target_hostile: bool,
    pub target_name: String,
    pub focus_exists: bool,
    pub power_type: i32,
    pub shapeshift_form: i32,
    #[serde(default = "default_neg_one_i32")]
    pub secondary_power_type: i32,
    pub secondary_power: Option<i64>,
    pub secondary_power_max: Option<i64>,
    pub pet_exists: bool,
    pub pet_dead: bool,
    pub player: UnitVitals,
    pub target: Option<UnitVitals>,
    pub focus: Option<UnitVitals>,
    pub available: bool,
    pub complete: bool,
}

impl Default for VitalsState {
    fn default() -> Self {
        Self {
            combat: false,
            player_dead: false,
            target_exists: false,
            target_dead: false,
            target_hostile: false,
            target_name: String::new(),
            focus_exists: false,
            power_type: 0,
            shapeshift_form: 0,
            secondary_power_type: -1,
            secondary_power: None,
            secondary_power_max: None,
            pet_exists: false,
            pet_dead: false,
            player: UnitVitals::default(),
            target: None,
            focus: None,
            available: false,
            complete: false,
        }
    }
}

/// Single buff/debuff entry parsed from `dom_pb`/`dom_pd`/`dom_tb`/`dom_td`/`dom_tdp`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AuraEntry {
    pub name: String,
    pub stacks: Option<i64>,
    pub remaining_sec: Option<f64>,
    pub remaining_text: String,
}

/// Single aura group with tri-state completeness metadata.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AuraGroupSnapshot {
    pub entries: Vec<AuraEntry>,
    pub available: bool,
    pub complete: bool,
}

/// Decoded `combat.auras` state across player/target buffs & debuffs (including player-only target debuffs).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AurasState {
    pub player_buffs: AuraGroupSnapshot,
    pub player_debuffs: AuraGroupSnapshot,
    pub target_buffs: AuraGroupSnapshot,
    pub target_debuffs: AuraGroupSnapshot,
    pub target_own_debuffs: AuraGroupSnapshot,
    pub available: bool,
    pub complete: bool,
}

/// Decoded `combat.casting` state from `State("domain.combat", "casting")`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CastingState {
    pub casting: bool,
    pub channeling: bool,
    pub empowered: bool,
    pub spell_id: i64,
    pub spell_name: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub elapsed_ms: i64,
    pub remaining_ms: i64,
    pub total_cast_ms: i64,
    pub not_interruptible: bool,
    pub is_trade_skill: bool,
    pub target_casting: bool,
    pub target_channeling: bool,
    pub target_spell_id: i64,
    pub target_spell_name: String,
    pub target_not_interruptible: bool,
}

impl CastingState {
    pub fn is_busy(&self) -> bool {
        self.casting || self.channeling || self.empowered
    }

    pub fn duration_ms(&self) -> i64 {
        if self.total_cast_ms > 0 {
            self.total_cast_ms
        } else if self.end_ms > self.start_ms && self.start_ms > 0 {
            self.end_ms - self.start_ms
        } else {
            0
        }
    }
}

/// Decoded `combat.cast` event with daemon monotonic timestamp.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CastEvent {
    pub unit: String,
    pub kind: String,
    pub spell_id: i64,
    pub spell_name: String,
    pub seq: u16,
    pub lost: u16,
    pub received_at_ns: u64,
}

/// Single actively cooling spell or item from `GlyphModule("dom_cd")`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CooldownEntry {
    #[serde(default = "default_cooldown_kind")]
    pub kind: String,
    pub tag: String,
    pub spell_id: Option<i64>,
    pub item_id: Option<i64>,
    pub name: String,
    pub remaining_sec: Option<f64>,
    pub remaining_text: String,
    pub charges: Option<i64>,
}

impl Default for CooldownEntry {
    fn default() -> Self {
        Self {
            kind: default_cooldown_kind(),
            tag: String::new(),
            spell_id: None,
            item_id: None,
            name: String::new(),
            remaining_sec: None,
            remaining_text: String::new(),
            charges: None,
        }
    }
}

/// Decoded `combat.cooldowns` state from `GlyphModule("dom_cd")`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CooldownsState {
    pub gcd_remaining_sec: Option<f64>,
    pub gcd_remaining_text: String,
    pub spells: Vec<CooldownEntry>,
    pub available: bool,
    pub complete: bool,
}

/// Decoded `combat.state` event.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CombatStateEvent {
    pub entered: bool,
    pub wow_ms: i64,
    pub seq: u16,
    pub lost: u16,
}

/// Decoded `combat.encounter` event.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EncounterEvent {
    pub phase: String,
    pub encounter_id: i64,
    pub name: String,
    pub difficulty_id: i64,
    pub group_size: i32,
    pub success: Option<bool>,
    pub wow_ms: i64,
    pub seq: u16,
    pub lost: u16,
}

/// Decoded `combat.player_dead` event.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayerDeadEvent {
    pub alive: bool,
    pub wow_ms: i64,
    pub seq: u16,
    pub lost: u16,
}

/// Decoded `combat.boss_alert` event (boss emotes, whispers, and monster yells).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BossAlertEvent {
    pub kind: String,
    pub sender: String,
    pub text: String,
    pub wow_ms: i64,
    pub seq: u16,
    pub lost: u16,
}

/// Decoded `combat.countdown` event (`START_TIMER` / `/countdown`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CountdownEvent {
    pub timer_type: i32,
    pub duration_sec: i32,
    pub total_sec: i32,
    pub wow_ms: i64,
    pub seq: u16,
    pub lost: u16,
}

/// Decoded `combat.boss_engage` event (`INSTANCE_ENCOUNTER_ENGAGE_UNIT`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BossEngageEvent {
    pub active_units: Vec<String>,
    pub wow_ms: i64,
    pub seq: u16,
    pub lost: u16,
}

/// Active cast/channel reading for a single boss unit (`boss1`..`boss5`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BossCastInfo {
    pub kind: String,
    pub spell_name: String,
    pub remaining_sec: Option<f64>,
    pub remaining_text: String,
    pub not_interruptible: Option<bool>,
}

/// Complete real-time state for a single active boss unit (`boss1`..`boss5`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BossUnitState {
    pub unit: String,
    pub index: u8,
    pub exists: bool,
    pub dead: bool,
    pub name: String,
    pub target_name: String,
    pub raid_target_icon: i32,
    pub hp: Option<i64>,
    pub hp_max: Option<i64>,
    pub power: Option<i64>,
    pub power_max: Option<i64>,
    pub power_type: i32,
    pub alt_power: Option<i64>,
    pub alt_power_max: Option<i64>,
    pub casting: Option<BossCastInfo>,
    pub buffs: AuraGroupSnapshot,
    pub debuffs: AuraGroupSnapshot,
}

impl BossUnitState {
    pub fn hp_pct(&self) -> Option<f64> {
        let (hp, max) = (self.hp?, self.hp_max?);
        if max <= 0 {
            return None;
        }
        Some((hp as f64 / max as f64) * 100.0)
    }

    pub fn power_pct(&self) -> Option<f64> {
        let (pw, max) = (self.power?, self.power_max?);
        if max <= 0 {
            return None;
        }
        Some((pw as f64 / max as f64) * 100.0)
    }
}

/// Decoded `combat.boss` state merging `State("boss_meta")`, `dom_boss`, `dom_bcast`, and `dom_b1b/d..dom_b5b/d`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BossesState {
    pub bosses: Vec<BossUnitState>,
    pub available: bool,
    pub complete: bool,
    pub wow_ms: i64,
}

fn default_congestion_ok() -> String {
    "ok".to_string()
}

/// Decoded `combat.log` state merging `State("log_filter")`, `GlyphModule("dom_clog")`, and
/// live queue/latency/congestion telemetry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CombatLogState {
    pub enabled: bool,
    pub restricted: bool,
    pub filter_index: i32,
    pub filter_name: String,
    pub source_flags: u32,
    pub dest_flags: u32,
    pub enabled_events_count: i32,
    pub unit_icons: bool,
    pub timestamp: bool,
    pub full_text: bool,
    pub is_temp_filter: bool,
    pub unit_braces: bool,
    pub spell_braces: bool,
    pub item_braces: bool,
    pub dropped_in_addon: u64,
    pub queue_depth: u32,
    pub queue_peak: u32,
    pub queue_lag_ms: u32,
    pub e2e_lag_ms: u32,
    pub e2e_lag_p95_ms: u32,
    pub lines_per_sec: u32,
    pub lost_total: u64,
    #[serde(default = "default_congestion_ok")]
    pub congestion: String,
    pub last_seq: u64,
    pub available: bool,
    pub complete: bool,
}

impl Default for CombatLogState {
    fn default() -> Self {
        Self {
            enabled: false,
            restricted: false,
            filter_index: 0,
            filter_name: String::new(),
            source_flags: 0,
            dest_flags: 0,
            enabled_events_count: 0,
            unit_icons: false,
            timestamp: false,
            full_text: false,
            is_temp_filter: false,
            unit_braces: false,
            spell_braces: false,
            item_braces: false,
            dropped_in_addon: 0,
            queue_depth: 0,
            queue_peak: 0,
            queue_lag_ms: 0,
            e2e_lag_ms: 0,
            e2e_lag_p95_ms: 0,
            lines_per_sec: 0,
            lost_total: 0,
            congestion: default_congestion_ok(),
            last_seq: 0,
            available: false,
            complete: false,
        }
    }
}

/// Single ordered combat log line decoded from `GlyphModule("dom_clog")` and emitted as `combat.log`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CombatLogEntryEvent {
    pub seq: u64,
    pub wow_ms: i64,
    pub lost: u32,
    pub text: String,
    pub received_at_ns: u64,
}

/// Decoded `combat.meter` real-time state from `State("domain.combat", "meter")`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MeterState {
    pub available: bool,
    pub in_combat: bool,
    pub cvar_enabled: bool,
    pub current_session_id: i64,
    pub last_completed_session_id: i64,
    pub session_count: i32,
    pub current_session_name: String,
}

/// Decoded `combat.meter_updated` event.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MeterUpdatedEvent {
    pub current_session_id: i64,
    pub last_completed_session_id: i64,
    pub session_count: i32,
    pub in_combat: bool,
    pub reason: String,
    pub seq: u16,
    pub lost: u16,
}

/// Decoded `combat.meter_reset` event.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MeterResetEvent {
    pub reset: bool,
    pub seq: u16,
    pub lost: u16,
}
