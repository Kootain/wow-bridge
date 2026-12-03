use serde::{Deserialize, Serialize};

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
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VitalsState {
    pub combat: bool,
    pub player_dead: bool,
    pub target_exists: bool,
    pub target_dead: bool,
    pub target_hostile: bool,
    pub focus_exists: bool,
    pub power_type: i32,
    pub player: UnitVitals,
    pub target: Option<UnitVitals>,
    pub focus: Option<UnitVitals>,
    pub available: bool,
    pub complete: bool,
}

/// Single buff/debuff entry parsed from `dom_pb`/`dom_pd`/`dom_tb`/`dom_td`.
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

/// Decoded `combat.auras` state across player/target buffs & debuffs.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AurasState {
    pub player_buffs: AuraGroupSnapshot,
    pub player_debuffs: AuraGroupSnapshot,
    pub target_buffs: AuraGroupSnapshot,
    pub target_debuffs: AuraGroupSnapshot,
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
        if self.end_ms > self.start_ms && self.start_ms > 0 {
            self.end_ms - self.start_ms
        } else {
            0
        }
    }
}

/// Decoded `combat.cast` event.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CastEvent {
    pub unit: String,
    pub kind: String,
    pub spell_id: i64,
    pub spell_name: String,
    pub seq: u16,
    pub lost: u16,
}

/// Single actively cooling spell from `GlyphModule("dom_cd")`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CooldownEntry {
    pub tag: String,
    pub spell_id: Option<i64>,
    pub name: String,
    pub remaining_sec: Option<f64>,
    pub remaining_text: String,
    pub charges: Option<i64>,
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
    pub success: Option<bool>,
    pub seq: u16,
    pub lost: u16,
}

/// Decoded `combat.player_dead` event.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayerDeadEvent {
    pub alive: bool,
    pub seq: u16,
    pub lost: u16,
}
