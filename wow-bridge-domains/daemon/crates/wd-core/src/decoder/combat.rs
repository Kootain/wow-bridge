use std::collections::HashMap;

use wb_proto::minipack::MpValue;
use wb_types::ipc::GlyphModuleState;
use wd_types::{
    AuraEntry, AuraGroupSnapshot, AurasState, CastEvent, CastingState, CombatLogEntryEvent,
    CombatLogState, CombatStateEvent, CooldownEntry, CooldownsState, EncounterEvent,
    MeterResetEvent, MeterState, MeterUpdatedEvent, PlayerDeadEvent, UnitVitals, VitalsState,
};

use super::{map_get_any, mp_to_bool, mp_to_i64, mp_to_string, parse_duration_text, parse_int_or_none};

/// Decoded `State("domain.combat", "vitals_meta")`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VitalsMeta {
    pub combat: bool,
    pub player_dead: bool,
    pub target_exists: Option<bool>,
    pub target_dead: bool,
    pub target_hostile: bool,
    pub target_name: String,
    pub focus_exists: Option<bool>,
    pub pet_exists: bool,
    pub pet_dead: bool,
    pub power_type: i32,
    pub player_hp_max: i64,
    pub player_power_max: i64,
    pub target_hp_max: i64,
    pub shapeshift_form: i32,
    pub secondary_power_type: i32,
    pub secondary_power: Option<i64>,
    pub secondary_power_max: Option<i64>,
}

impl Default for VitalsMeta {
    fn default() -> Self {
        Self {
            combat: false,
            player_dead: false,
            target_exists: None,
            target_dead: false,
            target_hostile: false,
            target_name: String::new(),
            focus_exists: None,
            pet_exists: false,
            pet_dead: false,
            power_type: 0,
            player_hp_max: -1,
            player_power_max: -1,
            target_hp_max: -1,
            shapeshift_form: 0,
            secondary_power_type: -1,
            secondary_power: None,
            secondary_power_max: None,
        }
    }
}

/// Decode `State("domain.combat", "vitals_meta")` (Plan A 5- or 10-element array + legacy map).
pub fn decode_vitals_meta(v: &MpValue) -> Option<VitalsMeta> {
    match v {
        MpValue::Array(arr) => {
            let flags = arr.first().and_then(mp_to_i64).unwrap_or(0) as u32;
            let sec_type = arr.get(6).and_then(mp_to_i64).unwrap_or(-1) as i32;
            let sec_cur = arr.get(7).and_then(mp_to_i64).filter(|&n| n >= 0);
            let sec_max = arr.get(8).and_then(mp_to_i64).filter(|&n| n > 0);
            let target_name = arr.get(9).and_then(mp_to_string).unwrap_or_default();
            Some(VitalsMeta {
                combat: (flags & 1) != 0,
                player_dead: (flags & 2) != 0,
                target_exists: Some((flags & 4) != 0),
                target_dead: (flags & 8) != 0,
                target_hostile: (flags & 16) != 0,
                target_name,
                focus_exists: Some((flags & 32) != 0),
                pet_exists: (flags & 64) != 0,
                pet_dead: (flags & 128) != 0,
                power_type: arr.get(1).and_then(mp_to_i64).unwrap_or(0) as i32,
                player_hp_max: arr.get(2).and_then(mp_to_i64).unwrap_or(-1),
                player_power_max: arr.get(3).and_then(mp_to_i64).unwrap_or(-1),
                target_hp_max: arr.get(4).and_then(mp_to_i64).unwrap_or(-1),
                shapeshift_form: arr.get(5).and_then(mp_to_i64).unwrap_or(0) as i32,
                secondary_power_type: sec_type,
                secondary_power: sec_cur,
                secondary_power_max: sec_max,
            })
        }
        MpValue::Map(_) => Some(VitalsMeta {
            combat: v.map_get("combat").and_then(mp_to_bool).unwrap_or(false),
            player_dead: v
                .map_get("player_dead")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            target_exists: v.map_get("target_exists").and_then(mp_to_bool),
            target_dead: v
                .map_get("target_dead")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            target_hostile: v
                .map_get("target_hostile")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            target_name: v
                .map_get("target_name")
                .and_then(mp_to_string)
                .unwrap_or_default(),
            focus_exists: v.map_get("focus_exists").and_then(mp_to_bool),
            pet_exists: v
                .map_get("pet_exists")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            pet_dead: v.map_get("pet_dead").and_then(mp_to_bool).unwrap_or(false),
            power_type: v.map_get("power_type").and_then(mp_to_i64).unwrap_or(0) as i32,
            player_hp_max: v.map_get("player_hp_max").and_then(mp_to_i64).unwrap_or(-1),
            player_power_max: v
                .map_get("player_power_max")
                .and_then(mp_to_i64)
                .unwrap_or(-1),
            target_hp_max: v.map_get("target_hp_max").and_then(mp_to_i64).unwrap_or(-1),
            shapeshift_form: v
                .map_get("shapeshift_form")
                .and_then(mp_to_i64)
                .unwrap_or(0) as i32,
            secondary_power_type: v
                .map_get("secondary_power_type")
                .and_then(mp_to_i64)
                .unwrap_or(-1) as i32,
            secondary_power: v
                .map_get("secondary_power")
                .and_then(mp_to_i64)
                .filter(|&n| n >= 0),
            secondary_power_max: v
                .map_get("secondary_power_max")
                .and_then(mp_to_i64)
                .filter(|&n| n > 0),
        }),
        _ => None,
    }
}

/// Merge `vitals_meta` and `GlyphModule("dom_v")` into `VitalsState`.
pub fn decode_vitals(
    meta: Option<&VitalsMeta>,
    glyph_available: bool,
    mod_v: Option<&GlyphModuleState>,
) -> VitalsState {
    let active_mod = if glyph_available { mod_v } else { None };
    let available = active_mod.is_some();
    let complete = active_mod.is_some_and(|m| m.complete);

    let mut parsed: HashMap<String, UnitVitals> = HashMap::new();
    if let Some(m) = active_mod {
        for row in &m.rows {
            if row.len() < 5 {
                continue;
            }
            let Some(raw_tag) = row[0].as_deref() else {
                continue;
            };
            let tag = raw_tag.trim();
            if tag.is_empty() {
                continue;
            }
            parsed.insert(
                tag.to_string(),
                UnitVitals {
                    hp: parse_int_or_none(row[1].as_deref()),
                    hp_max: parse_int_or_none(row[2].as_deref()),
                    power: parse_int_or_none(row[3].as_deref()),
                    power_max: parse_int_or_none(row[4].as_deref()),
                },
            );
        }
    }

    let p_raw = parsed.get("p").copied().unwrap_or_default();
    let p_hp_max_meta = meta.map_or(-1, |m| m.player_hp_max);
    let p_pw_max_meta = meta.map_or(-1, |m| m.player_power_max);
    let player = UnitVitals {
        hp: p_raw.hp,
        hp_max: p_raw
            .hp_max
            .or_else(|| (p_hp_max_meta > 0).then_some(p_hp_max_meta)),
        power: p_raw.power,
        power_max: p_raw
            .power_max
            .or_else(|| (p_pw_max_meta > 0).then_some(p_pw_max_meta)),
    };

    let has_t_row = parsed.contains_key("t");
    let target_exists = meta
        .and_then(|m| m.target_exists)
        .unwrap_or(has_t_row);
    let target = if target_exists || has_t_row {
        let t_raw = parsed.get("t").copied().unwrap_or_default();
        let t_hp_max_meta = meta.map_or(-1, |m| m.target_hp_max);
        Some(UnitVitals {
            hp: t_raw.hp,
            hp_max: t_raw
                .hp_max
                .or_else(|| (t_hp_max_meta > 0).then_some(t_hp_max_meta)),
            power: t_raw.power,
            power_max: t_raw.power_max,
        })
    } else {
        None
    };

    let has_f_row = parsed.contains_key("f");
    let focus_exists = meta
        .and_then(|m| m.focus_exists)
        .unwrap_or(has_f_row);
    let focus = if focus_exists || has_f_row {
        parsed.get("f").copied()
    } else {
        None
    };

    VitalsState {
        combat: meta.is_some_and(|m| m.combat),
        player_dead: meta.is_some_and(|m| m.player_dead),
        target_exists,
        target_dead: meta.is_some_and(|m| m.target_dead),
        target_hostile: meta.is_some_and(|m| m.target_hostile),
        target_name: meta.map(|m| m.target_name.clone()).unwrap_or_default(),
        focus_exists,
        power_type: meta.map_or(0, |m| m.power_type),
        shapeshift_form: meta.map_or(0, |m| m.shapeshift_form),
        secondary_power_type: meta.map_or(-1, |m| m.secondary_power_type),
        secondary_power: meta.and_then(|m| m.secondary_power),
        secondary_power_max: meta.and_then(|m| m.secondary_power_max),
        pet_exists: meta.is_some_and(|m| m.pet_exists),
        pet_dead: meta.is_some_and(|m| m.pet_dead),
        player,
        target,
        focus,
        available,
        complete,
    }
}

fn decode_aura_group(glyph_available: bool, mod_state: Option<&GlyphModuleState>) -> AuraGroupSnapshot {
    if !glyph_available {
        return AuraGroupSnapshot::default();
    }
    let Some(m) = mod_state else {
        return AuraGroupSnapshot::default();
    };
    let mut entries = Vec::with_capacity(m.rows.len());
    for row in &m.rows {
        let Some(raw_name) = row.first().and_then(|c| c.as_deref()) else {
            continue;
        };
        let name = raw_name.trim();
        if name.is_empty() {
            continue;
        }
        let stacks = row
            .get(1)
            .and_then(|c| parse_int_or_none(c.as_deref()));
        let rem_text = row
            .get(2)
            .and_then(|c| c.as_deref())
            .unwrap_or("")
            .trim()
            .to_string();
        let remaining_sec = parse_duration_text(Some(&rem_text));
        entries.push(AuraEntry {
            name: name.to_string(),
            stacks,
            remaining_sec,
            remaining_text: rem_text,
        });
    }
    AuraGroupSnapshot {
        entries,
        available: true,
        complete: m.complete,
    }
}

/// Decode all five aura Glyph modules (`dom_pb`, `dom_pd`, `dom_tb`, `dom_td`, `dom_tdp`).
pub fn decode_auras(
    glyph_available: bool,
    pb: Option<&GlyphModuleState>,
    pd: Option<&GlyphModuleState>,
    tb: Option<&GlyphModuleState>,
    td: Option<&GlyphModuleState>,
    tdp: Option<&GlyphModuleState>,
) -> AurasState {
    let player_buffs = decode_aura_group(glyph_available, pb);
    let player_debuffs = decode_aura_group(glyph_available, pd);
    let target_buffs = decode_aura_group(glyph_available, tb);
    let target_debuffs = decode_aura_group(glyph_available, td);
    let target_own_debuffs = decode_aura_group(glyph_available, tdp);

    let available = player_buffs.available
        || player_debuffs.available
        || target_buffs.available
        || target_debuffs.available
        || target_own_debuffs.available;
    let complete = player_buffs.available
        && player_buffs.complete
        && player_debuffs.available
        && player_debuffs.complete
        && target_buffs.available
        && target_buffs.complete
        && target_debuffs.available
        && target_debuffs.complete
        && (tdp.is_none() || (target_own_debuffs.available && target_own_debuffs.complete));

    AurasState {
        player_buffs,
        player_debuffs,
        target_buffs,
        target_debuffs,
        target_own_debuffs,
        available,
        complete,
    }
}

/// Decode `State("domain.combat", "casting")` (Plan A 7- or 10-element array + legacy short/long map keys).
pub fn decode_casting(v: &MpValue) -> Option<CastingState> {
    match v {
        MpValue::Array(arr) => {
            let flags = arr.first().and_then(mp_to_i64).unwrap_or(0) as u32;
            let start_ms = arr.get(3).and_then(mp_to_i64).unwrap_or(0);
            let end_ms = arr.get(4).and_then(mp_to_i64).unwrap_or(0);
            let elapsed_ms = arr.get(7).and_then(mp_to_i64).unwrap_or(0).max(0);
            let remaining_ms = arr.get(8).and_then(mp_to_i64).unwrap_or(0).max(0);
            let raw_total = arr.get(9).and_then(mp_to_i64).unwrap_or(0).max(0);
            let total_cast_ms = if raw_total > 0 {
                raw_total
            } else if end_ms > start_ms && start_ms > 0 {
                end_ms - start_ms
            } else {
                0
            };
            Some(CastingState {
                casting: (flags & 1) != 0,
                channeling: (flags & 2) != 0,
                empowered: (flags & 4) != 0,
                not_interruptible: (flags & 8) != 0,
                is_trade_skill: (flags & 16) != 0,
                target_casting: (flags & 32) != 0,
                target_channeling: (flags & 64) != 0,
                target_not_interruptible: (flags & 128) != 0,
                spell_id: arr.get(1).and_then(mp_to_i64).unwrap_or(0),
                spell_name: arr.get(2).and_then(mp_to_string).unwrap_or_default(),
                start_ms,
                end_ms,
                elapsed_ms,
                remaining_ms,
                total_cast_ms,
                target_spell_id: arr.get(5).and_then(mp_to_i64).unwrap_or(0),
                target_spell_name: arr.get(6).and_then(mp_to_string).unwrap_or_default(),
            })
        }
        MpValue::Map(_) => {
            let start_ms = map_get_any(v, &["s", "start_ms"])
                .and_then(mp_to_i64)
                .unwrap_or(0);
            let end_ms = map_get_any(v, &["e", "end_ms"])
                .and_then(mp_to_i64)
                .unwrap_or(0);
            let elapsed_ms = map_get_any(v, &["el", "elapsed_ms"])
                .and_then(mp_to_i64)
                .unwrap_or(0)
                .max(0);
            let remaining_ms = map_get_any(v, &["rem", "remaining_ms"])
                .and_then(mp_to_i64)
                .unwrap_or(0)
                .max(0);
            let raw_total = map_get_any(v, &["tot", "total_cast_ms"])
                .and_then(mp_to_i64)
                .unwrap_or(0)
                .max(0);
            let total_cast_ms = if raw_total > 0 {
                raw_total
            } else if end_ms > start_ms && start_ms > 0 {
                end_ms - start_ms
            } else {
                0
            };
            Some(CastingState {
                casting: map_get_any(v, &["c", "casting"])
                    .and_then(mp_to_bool)
                    .unwrap_or(false),
                channeling: map_get_any(v, &["ch", "channeling"])
                    .and_then(mp_to_bool)
                    .unwrap_or(false),
                empowered: map_get_any(v, &["emp", "empowered"])
                    .and_then(mp_to_bool)
                    .unwrap_or(false),
                spell_id: map_get_any(v, &["sid", "spell_id"])
                    .and_then(mp_to_i64)
                    .unwrap_or(0),
                spell_name: map_get_any(v, &["sn", "spell_name"])
                    .and_then(mp_to_string)
                    .unwrap_or_default(),
                start_ms,
                end_ms,
                elapsed_ms,
                remaining_ms,
                total_cast_ms,
                not_interruptible: map_get_any(v, &["ni", "not_interruptible"])
                    .and_then(mp_to_bool)
                    .unwrap_or(false),
                is_trade_skill: map_get_any(v, &["ts", "is_trade_skill"])
                    .and_then(mp_to_bool)
                    .unwrap_or(false),
                target_casting: map_get_any(v, &["tc", "target_casting"])
                    .and_then(mp_to_bool)
                    .unwrap_or(false),
                target_channeling: map_get_any(v, &["tch", "target_channeling"])
                    .and_then(mp_to_bool)
                    .unwrap_or(false),
                target_spell_id: map_get_any(v, &["tsid", "target_spell_id"])
                    .and_then(mp_to_i64)
                    .unwrap_or(0),
                target_spell_name: map_get_any(v, &["tsn", "target_spell_name"])
                    .and_then(mp_to_string)
                    .unwrap_or_default(),
                target_not_interruptible: map_get_any(v, &["tni", "target_not_interruptible"])
                    .and_then(mp_to_bool)
                    .unwrap_or(false),
            })
        }
        _ => None,
    }
}

/// Decode `GlyphModule("dom_cd")` (4-column and legacy 3-column formats, supporting spells and `i:<item_id>` items).
pub fn decode_cooldowns(
    glyph_available: bool,
    mod_cd: Option<&GlyphModuleState>,
) -> CooldownsState {
    if !glyph_available {
        return CooldownsState::default();
    }
    let Some(m) = mod_cd else {
        return CooldownsState::default();
    };

    let mut gcd_rem: Option<f64> = None;
    let mut gcd_text = String::new();
    let mut spells = Vec::new();

    for row in &m.rows {
        let Some(raw_tag) = row.first().and_then(|c| c.as_deref()) else {
            continue;
        };
        let tag = raw_tag.trim();
        if tag.is_empty() {
            continue;
        }

        let (name, rem_text, charges) = if row.len() >= 4 {
            (
                row[1].as_deref().unwrap_or("").trim().to_string(),
                row[2].as_deref().unwrap_or("").trim().to_string(),
                parse_int_or_none(row[3].as_deref()),
            )
        } else {
            (
                String::new(),
                row.get(1)
                    .and_then(|c| c.as_deref())
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                row.get(2).and_then(|c| parse_int_or_none(c.as_deref())),
            )
        };

        let rem_sec = parse_duration_text(Some(&rem_text));
        if tag == "gcd" {
            gcd_rem = rem_sec;
            gcd_text = rem_text;
            continue;
        }

        let (kind, spell_id, item_id) = if let Some(rest) = tag.strip_prefix("i:") {
            ("item".to_string(), None, parse_int_or_none(Some(rest)))
        } else {
            ("spell".to_string(), parse_int_or_none(Some(tag)), None)
        };

        spells.push(CooldownEntry {
            kind,
            tag: tag.to_string(),
            spell_id,
            item_id,
            name,
            remaining_sec: rem_sec,
            remaining_text: rem_text,
            charges,
        });
    }

    CooldownsState {
        gcd_remaining_sec: gcd_rem,
        gcd_remaining_text: gcd_text,
        spells,
        available: true,
        complete: m.complete,
    }
}

pub fn decode_cast_event(v: &MpValue, seq: u16, lost: u16, received_at_ns: u64) -> CastEvent {
    CastEvent {
        unit: v
            .map_get("unit")
            .and_then(mp_to_string)
            .unwrap_or_else(|| "player".to_string()),
        kind: v.map_get("kind").and_then(mp_to_string).unwrap_or_default(),
        spell_id: v.map_get("spell_id").and_then(mp_to_i64).unwrap_or(0),
        spell_name: v
            .map_get("spell_name")
            .and_then(mp_to_string)
            .unwrap_or_default(),
        seq,
        lost,
        received_at_ns,
    }
}

pub fn decode_combat_state_event(v: &MpValue, seq: u16, lost: u16) -> CombatStateEvent {
    CombatStateEvent {
        entered: v.map_get("entered").and_then(mp_to_bool).unwrap_or(false),
        seq,
        lost,
    }
}

pub fn decode_encounter_event(v: &MpValue, seq: u16, lost: u16) -> EncounterEvent {
    let success = match v.map_get("success") {
        Some(MpValue::Null) | None => None,
        Some(other) => mp_to_bool(other),
    };
    EncounterEvent {
        phase: v.map_get("phase").and_then(mp_to_string).unwrap_or_default(),
        encounter_id: v.map_get("encounter_id").and_then(mp_to_i64).unwrap_or(0),
        name: v.map_get("name").and_then(mp_to_string).unwrap_or_default(),
        difficulty_id: v.map_get("difficulty_id").and_then(mp_to_i64).unwrap_or(0),
        success,
        seq,
        lost,
    }
}

pub fn decode_player_dead_event(v: &MpValue, seq: u16, lost: u16) -> PlayerDeadEvent {
    PlayerDeadEvent {
        alive: v.map_get("alive").and_then(mp_to_bool).unwrap_or(true),
        seq,
        lost,
    }
}

/// Decoded `State("domain.combat", "log_filter")`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LogFilterMeta {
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
    pub dropped_in_addon: u64,
}

/// Decode `State("domain.combat", "log_filter")` (7-element Plan A array + legacy map).
pub fn decode_log_filter(v: &MpValue) -> Option<LogFilterMeta> {
    match v {
        MpValue::Array(arr) => {
            let flags = arr.first().and_then(mp_to_i64).unwrap_or(0) as u32;
            Some(LogFilterMeta {
                enabled: (flags & 1) != 0,
                restricted: (flags & 2) != 0,
                unit_icons: (flags & 4) != 0,
                timestamp: (flags & 8) != 0,
                full_text: (flags & 16) != 0,
                is_temp_filter: (flags & 32) != 0,
                filter_index: arr.get(1).and_then(mp_to_i64).unwrap_or(0) as i32,
                filter_name: arr.get(2).and_then(mp_to_string).unwrap_or_default(),
                source_flags: arr.get(3).and_then(mp_to_i64).unwrap_or(0) as u32,
                dest_flags: arr.get(4).and_then(mp_to_i64).unwrap_or(0) as u32,
                enabled_events_count: arr.get(5).and_then(mp_to_i64).unwrap_or(0) as i32,
                dropped_in_addon: arr.get(6).and_then(mp_to_i64).unwrap_or(0).max(0) as u64,
            })
        }
        MpValue::Map(_) => Some(LogFilterMeta {
            enabled: v.map_get("enabled").and_then(mp_to_bool).unwrap_or(false),
            restricted: v
                .map_get("restricted")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            filter_index: v.map_get("filter_index").and_then(mp_to_i64).unwrap_or(0) as i32,
            filter_name: v
                .map_get("filter_name")
                .and_then(mp_to_string)
                .unwrap_or_default(),
            source_flags: v.map_get("source_flags").and_then(mp_to_i64).unwrap_or(0) as u32,
            dest_flags: v.map_get("dest_flags").and_then(mp_to_i64).unwrap_or(0) as u32,
            enabled_events_count: v
                .map_get("enabled_events_count")
                .and_then(mp_to_i64)
                .unwrap_or(0) as i32,
            unit_icons: v
                .map_get("unit_icons")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            timestamp: v.map_get("timestamp").and_then(mp_to_bool).unwrap_or(false),
            full_text: v.map_get("full_text").and_then(mp_to_bool).unwrap_or(false),
            is_temp_filter: v
                .map_get("is_temp_filter")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            dropped_in_addon: v
                .map_get("dropped_in_addon")
                .and_then(mp_to_i64)
                .unwrap_or(0)
                .max(0) as u64,
        }),
        _ => None,
    }
}

/// Extract ordered new combat log entries from `GlyphModule("dom_clog")` with `seq > *last_seq`.
/// Updates `*last_seq` in place and computes exact `lost` gaps between consecutive entries.
pub fn extract_combat_log_entries(
    glyph_available: bool,
    mod_clog: Option<&GlyphModuleState>,
    last_seq: &mut u64,
    received_at_ns: u64,
) -> Vec<CombatLogEntryEvent> {
    if !glyph_available {
        return Vec::new();
    }
    let Some(m) = mod_clog else {
        return Vec::new();
    };

    let mut fresh: Vec<(u64, String)> = Vec::new();
    for row in &m.rows {
        if row.len() < 2 {
            continue;
        }
        let Some(seq_raw) = row[0].as_deref().and_then(|s| parse_int_or_none(Some(s))) else {
            continue;
        };
        if seq_raw <= 0 {
            continue;
        }
        let seq = seq_raw as u64;
        if seq <= *last_seq {
            continue;
        }
        let Some(text_raw) = row[1].as_deref() else {
            continue;
        };
        let text = text_raw.trim();
        if text.is_empty() {
            continue;
        }
        fresh.push((seq, text.to_string()));
    }

    if fresh.is_empty() {
        return Vec::new();
    }

    fresh.sort_by_key(|(seq, _)| *seq);
    fresh.dedup_by_key(|(seq, _)| *seq);

    let mut out = Vec::with_capacity(fresh.len());
    for (seq, text) in fresh {
        if seq <= *last_seq {
            continue;
        }
        let lost = if *last_seq == 0 {
            0
        } else {
            (seq.saturating_sub(*last_seq).saturating_sub(1)).min(u64::from(u32::MAX)) as u32
        };
        *last_seq = seq;
        out.push(CombatLogEntryEvent {
            seq,
            lost,
            text,
            received_at_ns,
        });
    }
    out
}

/// Merge `log_filter` metadata, `GlyphModule("dom_clog")` status, and `last_seq` into `CombatLogState`.
pub fn decode_combat_log_state(
    meta: Option<&LogFilterMeta>,
    glyph_available: bool,
    mod_clog: Option<&GlyphModuleState>,
    last_seq: u64,
) -> CombatLogState {
    let active_mod = if glyph_available { mod_clog } else { None };
    CombatLogState {
        enabled: meta.is_some_and(|m| m.enabled),
        restricted: meta.is_some_and(|m| m.restricted),
        filter_index: meta.map_or(0, |m| m.filter_index),
        filter_name: meta.map(|m| m.filter_name.clone()).unwrap_or_default(),
        source_flags: meta.map_or(0, |m| m.source_flags),
        dest_flags: meta.map_or(0, |m| m.dest_flags),
        enabled_events_count: meta.map_or(0, |m| m.enabled_events_count),
        unit_icons: meta.is_some_and(|m| m.unit_icons),
        timestamp: meta.is_some_and(|m| m.timestamp),
        full_text: meta.is_some_and(|m| m.full_text),
        is_temp_filter: meta.is_some_and(|m| m.is_temp_filter),
        dropped_in_addon: meta.map_or(0, |m| m.dropped_in_addon),
        last_seq,
        available: active_mod.is_some(),
        complete: active_mod.is_some_and(|m| m.complete),
    }
}

/// Decode `State("domain.combat", "meter")` (5-element Plan A array + legacy map).
pub fn decode_meter_state(v: &MpValue) -> Option<MeterState> {
    match v {
        MpValue::Array(arr) => {
            let flags = arr.first().and_then(mp_to_i64).unwrap_or(0) as u32;
            Some(MeterState {
                available: (flags & 1) != 0,
                in_combat: (flags & 2) != 0,
                cvar_enabled: (flags & 4) != 0,
                current_session_id: arr.get(1).and_then(mp_to_i64).unwrap_or(0),
                last_completed_session_id: arr.get(2).and_then(mp_to_i64).unwrap_or(0),
                session_count: arr.get(3).and_then(mp_to_i64).unwrap_or(0) as i32,
                current_session_name: arr.get(4).and_then(mp_to_string).unwrap_or_default(),
            })
        }
        MpValue::Map(_) => Some(MeterState {
            available: v.map_get("available").and_then(mp_to_bool).unwrap_or(false),
            in_combat: v.map_get("in_combat").and_then(mp_to_bool).unwrap_or(false),
            cvar_enabled: v
                .map_get("cvar_enabled")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            current_session_id: v
                .map_get("current_session_id")
                .and_then(mp_to_i64)
                .unwrap_or(0),
            last_completed_session_id: v
                .map_get("last_completed_session_id")
                .and_then(mp_to_i64)
                .unwrap_or(0),
            session_count: v
                .map_get("session_count")
                .and_then(mp_to_i64)
                .unwrap_or(0) as i32,
            current_session_name: v
                .map_get("current_session_name")
                .and_then(mp_to_string)
                .unwrap_or_default(),
        }),
        _ => None,
    }
}

pub fn decode_meter_updated_event(v: &MpValue, seq: u16, lost: u16) -> MeterUpdatedEvent {
    MeterUpdatedEvent {
        current_session_id: v
            .map_get("current_session_id")
            .and_then(mp_to_i64)
            .unwrap_or(0),
        last_completed_session_id: v
            .map_get("last_completed_session_id")
            .and_then(mp_to_i64)
            .unwrap_or(0),
        session_count: v
            .map_get("session_count")
            .and_then(mp_to_i64)
            .unwrap_or(0) as i32,
        in_combat: v.map_get("in_combat").and_then(mp_to_bool).unwrap_or(false),
        reason: v
            .map_get("reason")
            .and_then(mp_to_string)
            .unwrap_or_default(),
        seq,
        lost,
    }
}

pub fn decode_meter_reset_event(v: &MpValue, seq: u16, lost: u16) -> MeterResetEvent {
    MeterResetEvent {
        reset: v.map_get("reset").and_then(mp_to_bool).unwrap_or(true),
        seq,
        lost,
    }
}
