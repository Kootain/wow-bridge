use std::collections::HashMap;

use wb_proto::minipack::MpValue;
use wb_types::ipc::GlyphModuleState;
use wd_types::{
    AuraEntry, AuraGroupSnapshot, AurasState, CastEvent, CastingState, CombatStateEvent,
    CooldownEntry, CooldownsState, EncounterEvent, PlayerDeadEvent, UnitVitals, VitalsState,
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
    pub focus_exists: Option<bool>,
    pub power_type: i32,
    pub player_hp_max: i64,
    pub player_power_max: i64,
    pub target_hp_max: i64,
}

impl Default for VitalsMeta {
    fn default() -> Self {
        Self {
            combat: false,
            player_dead: false,
            target_exists: None,
            target_dead: false,
            target_hostile: false,
            focus_exists: None,
            power_type: 0,
            player_hp_max: -1,
            player_power_max: -1,
            target_hp_max: -1,
        }
    }
}

/// Decode `State("domain.combat", "vitals_meta")` (Plan A array + legacy map).
pub fn decode_vitals_meta(v: &MpValue) -> Option<VitalsMeta> {
    match v {
        MpValue::Array(arr) => {
            let flags = arr.first().and_then(mp_to_i64).unwrap_or(0) as u32;
            Some(VitalsMeta {
                combat: (flags & 1) != 0,
                player_dead: (flags & 2) != 0,
                target_exists: Some((flags & 4) != 0),
                target_dead: (flags & 8) != 0,
                target_hostile: (flags & 16) != 0,
                focus_exists: Some((flags & 32) != 0),
                power_type: arr.get(1).and_then(mp_to_i64).unwrap_or(0) as i32,
                player_hp_max: arr.get(2).and_then(mp_to_i64).unwrap_or(-1),
                player_power_max: arr.get(3).and_then(mp_to_i64).unwrap_or(-1),
                target_hp_max: arr.get(4).and_then(mp_to_i64).unwrap_or(-1),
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
            focus_exists: v.map_get("focus_exists").and_then(mp_to_bool),
            power_type: v.map_get("power_type").and_then(mp_to_i64).unwrap_or(0) as i32,
            player_hp_max: v.map_get("player_hp_max").and_then(mp_to_i64).unwrap_or(-1),
            player_power_max: v
                .map_get("player_power_max")
                .and_then(mp_to_i64)
                .unwrap_or(-1),
            target_hp_max: v.map_get("target_hp_max").and_then(mp_to_i64).unwrap_or(-1),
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
        focus_exists,
        power_type: meta.map_or(0, |m| m.power_type),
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

/// Decode all four aura Glyph modules (`dom_pb`, `dom_pd`, `dom_tb`, `dom_td`).
pub fn decode_auras(
    glyph_available: bool,
    pb: Option<&GlyphModuleState>,
    pd: Option<&GlyphModuleState>,
    tb: Option<&GlyphModuleState>,
    td: Option<&GlyphModuleState>,
) -> AurasState {
    let player_buffs = decode_aura_group(glyph_available, pb);
    let player_debuffs = decode_aura_group(glyph_available, pd);
    let target_buffs = decode_aura_group(glyph_available, tb);
    let target_debuffs = decode_aura_group(glyph_available, td);

    let available = player_buffs.available
        || player_debuffs.available
        || target_buffs.available
        || target_debuffs.available;
    let complete = player_buffs.available
        && player_buffs.complete
        && player_debuffs.available
        && player_debuffs.complete
        && target_buffs.available
        && target_buffs.complete
        && target_debuffs.available
        && target_debuffs.complete;

    AurasState {
        player_buffs,
        player_debuffs,
        target_buffs,
        target_debuffs,
        available,
        complete,
    }
}

/// Decode `State("domain.combat", "casting")` (Plan A array + legacy short/long map keys).
pub fn decode_casting(v: &MpValue) -> Option<CastingState> {
    match v {
        MpValue::Array(arr) => {
            let flags = arr.first().and_then(mp_to_i64).unwrap_or(0) as u32;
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
                start_ms: arr.get(3).and_then(mp_to_i64).unwrap_or(0),
                end_ms: arr.get(4).and_then(mp_to_i64).unwrap_or(0),
                target_spell_id: arr.get(5).and_then(mp_to_i64).unwrap_or(0),
                target_spell_name: arr.get(6).and_then(mp_to_string).unwrap_or_default(),
            })
        }
        MpValue::Map(_) => Some(CastingState {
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
            start_ms: map_get_any(v, &["s", "start_ms"])
                .and_then(mp_to_i64)
                .unwrap_or(0),
            end_ms: map_get_any(v, &["e", "end_ms"])
                .and_then(mp_to_i64)
                .unwrap_or(0),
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
        }),
        _ => None,
    }
}

/// Decode `GlyphModule("dom_cd")` (4-column and legacy 3-column formats).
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

        spells.push(CooldownEntry {
            tag: tag.to_string(),
            spell_id: parse_int_or_none(Some(tag)),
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

pub fn decode_cast_event(v: &MpValue, seq: u16, lost: u16) -> CastEvent {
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
