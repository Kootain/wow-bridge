use std::collections::{BTreeMap, HashMap, VecDeque};

use wb_proto::minipack::MpValue;
use wb_types::ipc::GlyphModuleState;
use wd_types::{
    AuraEntry, AuraGroupSnapshot, AurasState, BossAlertEvent, BossCastInfo, BossEngageEvent,
    BossUnitState, BossesState, CastEvent, CastingState, CombatLogEntryEvent, CombatLogState,
    CombatStateEvent, CooldownEntry, CooldownsState, CountdownEvent, EncounterEvent,
    MeterResetEvent, MeterState, MeterUpdatedEvent, PlayerDeadEvent, UnitVitals, VitalsState,
};

use super::{
    as_str_list, map_get_any, mp_to_bool, mp_to_i64, mp_to_string, parse_duration_text,
    parse_int_or_none,
};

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
        wow_ms: v.map_get("wow_ms").and_then(mp_to_i64).unwrap_or(0),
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
        group_size: v
            .map_get("group_size")
            .and_then(mp_to_i64)
            .unwrap_or(0)
            .max(0) as i32,
        success,
        wow_ms: v.map_get("wow_ms").and_then(mp_to_i64).unwrap_or(0),
        seq,
        lost,
    }
}

pub fn decode_player_dead_event(v: &MpValue, seq: u16, lost: u16) -> PlayerDeadEvent {
    PlayerDeadEvent {
        alive: v.map_get("alive").and_then(mp_to_bool).unwrap_or(true),
        wow_ms: v.map_get("wow_ms").and_then(mp_to_i64).unwrap_or(0),
        seq,
        lost,
    }
}

pub fn decode_boss_alert_event(v: &MpValue, seq: u16, lost: u16) -> BossAlertEvent {
    BossAlertEvent {
        kind: v.map_get("kind").and_then(mp_to_string).unwrap_or_default(),
        sender: v.map_get("sender").and_then(mp_to_string).unwrap_or_default(),
        text: v.map_get("text").and_then(mp_to_string).unwrap_or_default(),
        wow_ms: v.map_get("wow_ms").and_then(mp_to_i64).unwrap_or(0),
        seq,
        lost,
    }
}

pub fn decode_countdown_event(v: &MpValue, seq: u16, lost: u16) -> CountdownEvent {
    CountdownEvent {
        timer_type: v.map_get("timer_type").and_then(mp_to_i64).unwrap_or(0) as i32,
        duration_sec: v.map_get("duration_sec").and_then(mp_to_i64).unwrap_or(0) as i32,
        total_sec: v.map_get("total_sec").and_then(mp_to_i64).unwrap_or(0) as i32,
        wow_ms: v.map_get("wow_ms").and_then(mp_to_i64).unwrap_or(0),
        seq,
        lost,
    }
}

pub fn decode_boss_engage_event(v: &MpValue, seq: u16, lost: u16) -> BossEngageEvent {
    let active_units = v
        .map_get("active_units")
        .and_then(as_str_list)
        .unwrap_or_default();
    BossEngageEvent {
        active_units,
        wow_ms: v.map_get("wow_ms").and_then(mp_to_i64).unwrap_or(0),
        seq,
        lost,
    }
}

/// Decoded `State("domain.combat", "boss_meta")`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BossMeta {
    pub exists_mask: u32,
    pub dead_mask: u32,
    pub cast_kind_mask: u32,
    pub ni_known_mask: u32,
    pub ni_val_mask: u32,
    pub power_types: [i32; 5],
    pub alt_powers: [Option<i64>; 5],
    pub alt_power_maxes: [Option<i64>; 5],
    pub wow_ms: i64,
}

impl Default for BossMeta {
    fn default() -> Self {
        Self {
            exists_mask: 0,
            dead_mask: 0,
            cast_kind_mask: 0,
            ni_known_mask: 0,
            ni_val_mask: 0,
            power_types: [0; 5],
            alt_powers: [None; 5],
            alt_power_maxes: [None; 5],
            wow_ms: 0,
        }
    }
}

fn decode_5_i32(v: Option<&MpValue>, default_val: i32) -> [i32; 5] {
    let mut out = [default_val; 5];
    if let Some(MpValue::Array(arr)) = v {
        for (i, slot) in out.iter_mut().enumerate() {
            if let Some(n) = arr.get(i).and_then(mp_to_i64) {
                *slot = n as i32;
            }
        }
    }
    out
}

fn decode_5_opt_nonneg(v: Option<&MpValue>, positive_only: bool) -> [Option<i64>; 5] {
    let mut out = [None; 5];
    if let Some(MpValue::Array(arr)) = v {
        for (i, slot) in out.iter_mut().enumerate() {
            if let Some(n) = arr.get(i).and_then(mp_to_i64) {
                let valid = if positive_only { n > 0 } else { n >= 0 };
                if valid {
                    *slot = Some(n);
                }
            }
        }
    }
    out
}

/// Decode `State("domain.combat", "boss_meta")` (9-element Plan A positional array).
pub fn decode_boss_meta(v: &MpValue) -> Option<BossMeta> {
    let MpValue::Array(arr) = v else {
        return None;
    };
    Some(BossMeta {
        exists_mask: arr.first().and_then(mp_to_i64).unwrap_or(0) as u32,
        dead_mask: arr.get(1).and_then(mp_to_i64).unwrap_or(0) as u32,
        cast_kind_mask: arr.get(2).and_then(mp_to_i64).unwrap_or(0) as u32,
        ni_known_mask: arr.get(3).and_then(mp_to_i64).unwrap_or(0) as u32,
        ni_val_mask: arr.get(4).and_then(mp_to_i64).unwrap_or(0) as u32,
        power_types: decode_5_i32(arr.get(5), 0),
        alt_powers: decode_5_opt_nonneg(arr.get(6), false),
        alt_power_maxes: decode_5_opt_nonneg(arr.get(7), true),
        wow_ms: arr.get(8).and_then(mp_to_i64).unwrap_or(0),
    })
}

/// Merge `boss_meta`, `dom_boss`, `dom_bcast`, and `dom_b1b/d..dom_b5b/d` into [`BossesState`].
pub fn decode_bosses(
    meta: Option<&BossMeta>,
    glyph_available: bool,
    glyph_modules: &BTreeMap<String, GlyphModuleState>,
) -> BossesState {
    let mod_boss = if glyph_available {
        glyph_modules.get("dom_boss")
    } else {
        None
    };
    let mod_bcast = if glyph_available {
        glyph_modules.get("dom_bcast")
    } else {
        None
    };

    let mut boss_rows: HashMap<
        u8,
        (
            String,
            String,
            Option<i64>,
            Option<i64>,
            Option<i64>,
            Option<i64>,
            i32,
        ),
    > = HashMap::new();
    if let Some(m) = mod_boss {
        for row in &m.rows {
            if row.len() < 7 {
                continue;
            }
            let Some(tag) = row[0].as_deref().map(str::trim) else {
                continue;
            };
            let Some(idx) = tag.strip_prefix('b').and_then(|s| s.parse::<u8>().ok()) else {
                continue;
            };
            if !(1..=5).contains(&idx) {
                continue;
            }
            let name = row[1].as_deref().unwrap_or("").trim().to_string();
            let target_name = row[2].as_deref().unwrap_or("").trim().to_string();
            let icon = row
                .get(7)
                .and_then(|c| c.as_deref())
                .and_then(|s| s.trim().parse::<i32>().ok())
                .filter(|v| (1..=8).contains(v))
                .unwrap_or(0);
            boss_rows.insert(
                idx,
                (
                    name,
                    target_name,
                    parse_int_or_none(row[3].as_deref()),
                    parse_int_or_none(row[4].as_deref()),
                    parse_int_or_none(row[5].as_deref()),
                    parse_int_or_none(row[6].as_deref()),
                    icon,
                ),
            );
        }
    }

    let mut cast_rows: HashMap<u8, (String, String)> = HashMap::new();
    if let Some(m) = mod_bcast {
        for row in &m.rows {
            if row.len() < 3 {
                continue;
            }
            let Some(tag) = row[0].as_deref().map(str::trim) else {
                continue;
            };
            let Some(idx) = tag.strip_prefix('b').and_then(|s| s.parse::<u8>().ok()) else {
                continue;
            };
            if !(1..=5).contains(&idx) {
                continue;
            }
            let spell_name = row[1].as_deref().unwrap_or("").trim().to_string();
            let rem_text = row[2].as_deref().unwrap_or("").trim().to_string();
            if !spell_name.is_empty() {
                cast_rows.insert(idx, (spell_name, rem_text));
            }
        }
    }

    let mut bosses = Vec::new();
    let mut all_complete = mod_boss.is_some_and(|m| m.complete)
        && mod_bcast.map_or(true, |m| m.complete);

    for idx in 1..=5u8 {
        let bit = 1u32 << (idx - 1);
        let exists_meta = meta.is_some_and(|m| (m.exists_mask & bit) != 0);
        let has_row = boss_rows.contains_key(&idx);
        if !exists_meta && !has_row {
            continue;
        }
        let i = usize::from(idx - 1);
        let dead = meta.is_some_and(|m| (m.dead_mask & bit) != 0);
        let (name, target_name, hp, hp_max, power, power_max, raid_target_icon) = boss_rows
            .remove(&idx)
            .unwrap_or_else(|| (String::new(), String::new(), None, None, None, None, 0));

        let cast_kind_bits = meta.map_or(0, |m| (m.cast_kind_mask >> (2 * i)) & 0b11);
        let casting = if let Some((spell_name, rem_text)) = cast_rows.remove(&idx) {
            let kind = if cast_kind_bits == 2 {
                "channel"
            } else {
                "cast"
            }
            .to_string();
            let not_interruptible = meta.and_then(|m| {
                if (m.ni_known_mask & bit) != 0 {
                    Some((m.ni_val_mask & bit) != 0)
                } else {
                    None
                }
            });
            let remaining_sec = parse_duration_text(Some(&rem_text));
            Some(BossCastInfo {
                kind,
                spell_name,
                remaining_sec,
                remaining_text: rem_text,
                not_interruptible,
            })
        } else {
            None
        };

        let buff_key = format!("dom_b{idx}b");
        let debuff_key = format!("dom_b{idx}d");
        let buffs = decode_aura_group(glyph_available, glyph_modules.get(&buff_key));
        let debuffs = decode_aura_group(glyph_available, glyph_modules.get(&debuff_key));
        if !dead && glyph_modules.contains_key(&buff_key) && !buffs.complete {
            all_complete = false;
        }
        if !dead && glyph_modules.contains_key(&debuff_key) && !debuffs.complete {
            all_complete = false;
        }

        bosses.push(BossUnitState {
            unit: format!("boss{idx}"),
            index: idx,
            exists: true,
            dead,
            name,
            target_name,
            raid_target_icon,
            hp,
            hp_max,
            power,
            power_max,
            power_type: meta.map_or(0, |m| m.power_types[i]),
            alt_power: meta.and_then(|m| m.alt_powers[i]),
            alt_power_max: meta.and_then(|m| m.alt_power_maxes[i]),
            casting,
            buffs,
            debuffs,
        });
    }

    let available = mod_boss.is_some() || meta.is_some();
    let complete = if bosses.is_empty() {
        available && mod_boss.map_or(true, |m| m.complete)
    } else {
        available && all_complete
    };

    BossesState {
        bosses,
        available,
        complete,
        wow_ms: meta.map_or(0, |m| m.wow_ms),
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
    pub unit_braces: bool,
    pub spell_braces: bool,
    pub item_braces: bool,
    pub dropped_in_addon: u64,
    pub queue_depth: u32,
    pub queue_peak: u32,
    pub queue_lag_ms: u32,
}

/// Decode `State("domain.combat", "log_filter")` (10-element Plan A array + legacy 7-element/map).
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
                unit_braces: (flags & 64) != 0,
                spell_braces: (flags & 128) != 0,
                item_braces: (flags & 256) != 0,
                filter_index: arr.get(1).and_then(mp_to_i64).unwrap_or(0) as i32,
                filter_name: arr.get(2).and_then(mp_to_string).unwrap_or_default(),
                source_flags: arr.get(3).and_then(mp_to_i64).unwrap_or(0) as u32,
                dest_flags: arr.get(4).and_then(mp_to_i64).unwrap_or(0) as u32,
                enabled_events_count: arr.get(5).and_then(mp_to_i64).unwrap_or(0) as i32,
                dropped_in_addon: arr.get(6).and_then(mp_to_i64).unwrap_or(0).max(0) as u64,
                queue_depth: arr.get(7).and_then(mp_to_i64).unwrap_or(0).max(0) as u32,
                queue_peak: arr.get(8).and_then(mp_to_i64).unwrap_or(0).max(0) as u32,
                queue_lag_ms: arr.get(9).and_then(mp_to_i64).unwrap_or(0).max(0) as u32,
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
            unit_braces: v
                .map_get("unit_braces")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            spell_braces: v
                .map_get("spell_braces")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            item_braces: v
                .map_get("item_braces")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            dropped_in_addon: v
                .map_get("dropped_in_addon")
                .and_then(mp_to_i64)
                .unwrap_or(0)
                .max(0) as u64,
            queue_depth: v
                .map_get("queue_depth")
                .and_then(mp_to_i64)
                .unwrap_or(0)
                .max(0) as u32,
            queue_peak: v
                .map_get("queue_peak")
                .and_then(mp_to_i64)
                .unwrap_or(0)
                .max(0) as u32,
            queue_lag_ms: v
                .map_get("queue_lag_ms")
                .and_then(mp_to_i64)
                .unwrap_or(0)
                .max(0) as u32,
        }),
        _ => None,
    }
}

/// Rolling latency, throughput, loss, and congestion tracker for `combat.log`.
#[derive(Debug, Default)]
pub struct CombatLogMetricsTracker {
    clock_offset_ms: Option<i64>,
    recent_lags_ms: VecDeque<u32>,
    recent_arrival_ns: VecDeque<u64>,
    last_e2e_lag_ms: u32,
    lost_total: u64,
    last_lost_at_ns: Option<u64>,
    last_dropped_in_addon: u64,
    last_drop_at_ns: Option<u64>,
}

impl CombatLogMetricsTracker {
    const LAG_WINDOW: usize = 64;
    const RATE_WINDOW_NS: u64 = 1_000_000_000;
    const LOSS_HOLD_NS: u64 = 5_000_000_000;
    const DROP_HOLD_NS: u64 = 10_000_000_000;

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn observe_entries(&mut self, entries: &[CombatLogEntryEvent], now_ns: u64) {
        for ev in entries {
            let arrival_ns = if ev.received_at_ns > 0 {
                ev.received_at_ns
            } else {
                now_ns
            };
            self.recent_arrival_ns.push_back(arrival_ns);
            if ev.lost > 0 {
                self.lost_total = self.lost_total.saturating_add(u64::from(ev.lost));
                self.last_lost_at_ns = Some(arrival_ns);
            }
            if ev.wow_ms > 0 && arrival_ns > 0 {
                let arrival_ms = (arrival_ns / 1_000_000) as i64;
                let raw_diff = arrival_ms - ev.wow_ms;
                let base = match self.clock_offset_ms {
                    Some(prev) if raw_diff < prev => {
                        self.clock_offset_ms = Some(raw_diff);
                        raw_diff
                    }
                    Some(prev) => prev,
                    None => {
                        self.clock_offset_ms = Some(raw_diff);
                        raw_diff
                    }
                };
                let lag = (raw_diff - base).clamp(0, 60_000) as u32;
                self.last_e2e_lag_ms = lag;
                if self.recent_lags_ms.len() >= Self::LAG_WINDOW {
                    self.recent_lags_ms.pop_front();
                }
                self.recent_lags_ms.push_back(lag);
            }
        }
        self.prune(now_ns);
    }

    pub fn observe_filter_meta(&mut self, meta: &LogFilterMeta, now_ns: u64) {
        if meta.dropped_in_addon > self.last_dropped_in_addon {
            self.last_dropped_in_addon = meta.dropped_in_addon;
            self.last_drop_at_ns = Some(now_ns);
        }
        self.prune(now_ns);
    }

    fn prune(&mut self, now_ns: u64) {
        while let Some(&ts) = self.recent_arrival_ns.front() {
            if now_ns.saturating_sub(ts) > Self::RATE_WINDOW_NS {
                self.recent_arrival_ns.pop_front();
            } else {
                break;
            }
        }
    }

    pub fn lines_per_sec(&self) -> u32 {
        self.recent_arrival_ns.len() as u32
    }

    pub fn e2e_lag_ms(&self) -> u32 {
        self.last_e2e_lag_ms
    }

    pub fn e2e_lag_p95_ms(&self) -> u32 {
        if self.recent_lags_ms.is_empty() {
            return 0;
        }
        let mut sorted: Vec<u32> = self.recent_lags_ms.iter().copied().collect();
        sorted.sort_unstable();
        let idx = ((sorted.len().saturating_mul(95)) / 100).min(sorted.len() - 1);
        sorted[idx]
    }

    pub fn lost_total(&self) -> u64 {
        self.lost_total
    }

    pub fn classify_congestion(&self, meta: Option<&LogFilterMeta>, now_ns: u64) -> &'static str {
        let qd = meta.map_or(0, |m| m.queue_depth);
        let ql = meta.map_or(0, |m| m.queue_lag_ms);
        let e2e = self.last_e2e_lag_ms;
        let p95 = self.e2e_lag_p95_ms();
        let recent_lost = self
            .last_lost_at_ns
            .is_some_and(|ts| now_ns.saturating_sub(ts) <= Self::LOSS_HOLD_NS);
        let recent_drop = self
            .last_drop_at_ns
            .is_some_and(|ts| now_ns.saturating_sub(ts) <= Self::DROP_HOLD_NS);

        if qd >= 200 || ql >= 800 || e2e >= 1000 || recent_lost || recent_drop {
            "congested"
        } else if qd >= 28 || ql >= 250 || e2e >= 350 || p95 >= 400 {
            "elevated"
        } else {
            "ok"
        }
    }
}

/// Extract ordered new combat log entries from `GlyphModule("dom_clog")` with `seq > *last_seq`.
/// Supports both 3-column `[seq, wow_ms, text]` and legacy 2-column `[seq, text]` formats.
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

    let mut fresh: Vec<(u64, i64, String)> = Vec::new();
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
        let (wow_ms, text_opt) = if row.len() >= 3 {
            let ms = row[1]
                .as_deref()
                .and_then(|s| parse_int_or_none(Some(s)))
                .unwrap_or(0);
            (ms, row[2].as_deref())
        } else {
            (0, row[1].as_deref())
        };
        let Some(text_raw) = text_opt else {
            continue;
        };
        let text = text_raw.trim();
        if text.is_empty() {
            continue;
        }
        fresh.push((seq, wow_ms, text.to_string()));
    }

    if fresh.is_empty() {
        return Vec::new();
    }

    fresh.sort_by_key(|(seq, _, _)| *seq);
    fresh.dedup_by_key(|(seq, _, _)| *seq);

    let mut out = Vec::with_capacity(fresh.len());
    for (seq, wow_ms, text) in fresh {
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
            wow_ms,
            lost,
            text,
            received_at_ns,
        });
    }
    out
}

/// Merge `log_filter` metadata, `GlyphModule("dom_clog")` status, `last_seq`, and live telemetry
/// into `CombatLogState`.
pub fn decode_combat_log_state(
    meta: Option<&LogFilterMeta>,
    glyph_available: bool,
    mod_clog: Option<&GlyphModuleState>,
    last_seq: u64,
    metrics: &CombatLogMetricsTracker,
    now_ns: u64,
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
        unit_braces: meta.is_some_and(|m| m.unit_braces),
        spell_braces: meta.is_some_and(|m| m.spell_braces),
        item_braces: meta.is_some_and(|m| m.item_braces),
        dropped_in_addon: meta.map_or(0, |m| m.dropped_in_addon),
        queue_depth: meta.map_or(0, |m| m.queue_depth),
        queue_peak: meta.map_or(0, |m| m.queue_peak),
        queue_lag_ms: meta.map_or(0, |m| m.queue_lag_ms),
        e2e_lag_ms: metrics.e2e_lag_ms(),
        e2e_lag_p95_ms: metrics.e2e_lag_p95_ms(),
        lines_per_sec: metrics.lines_per_sec(),
        lost_total: metrics.lost_total(),
        congestion: metrics.classify_congestion(meta, now_ns).to_string(),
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
