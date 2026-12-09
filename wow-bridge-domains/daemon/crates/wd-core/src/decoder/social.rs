use std::collections::BTreeMap;

use wb_proto::minipack::MpValue;
use wb_types::ipc::GlyphModuleState;
use wd_types::{
    GroupChangedEvent, GroupMember, GroupState, MarkedUnit, RaidTargetChangedEvent,
    ReadyCheckEvent,
};

use super::{mp_to_bool, mp_to_i64, mp_to_string, parse_int_or_none};

/// Decoded `State("domain.social", "group")` fast summary.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GroupStateBase {
    pub in_group: bool,
    pub in_raid: bool,
    pub size: i32,
    pub is_leader: bool,
    pub is_assistant: bool,
    pub roster_rev: u64,
    pub updated_wow_ms: i64,
}

/// Decoded `Stream("domain.social", "roster")` full snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DecodedRosterStream {
    pub in_group: bool,
    pub in_raid: bool,
    pub size: i32,
    pub is_leader: bool,
    pub is_assistant: bool,
    pub roster_rev: u64,
    pub updated_wow_ms: i64,
    pub members: Vec<GroupMember>,
}

fn decode_role_enum(v: Option<&MpValue>) -> String {
    match v {
        Some(MpValue::Str(s)) if !s.is_empty() => s.to_ascii_uppercase(),
        other => match other.and_then(mp_to_i64).unwrap_or(0) {
            1 => "TANK".to_string(),
            2 => "HEALER".to_string(),
            3 => "DAMAGER".to_string(),
            _ => "NONE".to_string(),
        },
    }
}

fn decode_raid_role_enum(v: Option<&MpValue>) -> String {
    match v {
        Some(MpValue::Str(s)) if !s.is_empty() => s.to_ascii_uppercase(),
        other => match other.and_then(mp_to_i64).unwrap_or(0) {
            1 => "MAINTANK".to_string(),
            2 => "MAINASSIST".to_string(),
            _ => "NONE".to_string(),
        },
    }
}

/// Decode `State("domain.social", "group")` (Plan A 4-element array or named map).
pub fn decode_group_state(v: &MpValue) -> Option<GroupStateBase> {
    match v {
        MpValue::Array(arr) => {
            let flags = arr.first().and_then(mp_to_i64).unwrap_or(0) as u32;
            Some(GroupStateBase {
                in_group: (flags & 1) != 0,
                in_raid: (flags & 2) != 0,
                is_leader: (flags & 4) != 0,
                is_assistant: (flags & 8) != 0,
                size: arr.get(1).and_then(mp_to_i64).unwrap_or(0).max(0) as i32,
                roster_rev: arr.get(2).and_then(mp_to_i64).unwrap_or(0).max(0) as u64,
                updated_wow_ms: arr.get(3).and_then(mp_to_i64).unwrap_or(0),
            })
        }
        MpValue::Map(_) => Some(GroupStateBase {
            in_group: v.map_get("in_group").and_then(mp_to_bool).unwrap_or(false),
            in_raid: v.map_get("in_raid").and_then(mp_to_bool).unwrap_or(false),
            size: v.map_get("size").and_then(mp_to_i64).unwrap_or(0).max(0) as i32,
            is_leader: v.map_get("is_leader").and_then(mp_to_bool).unwrap_or(false),
            is_assistant: v
                .map_get("is_assistant")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            roster_rev: v
                .map_get("roster_rev")
                .and_then(mp_to_i64)
                .unwrap_or(0)
                .max(0) as u64,
            updated_wow_ms: v
                .map_get("updated_wow_ms")
                .and_then(mp_to_i64)
                .unwrap_or(0),
        }),
        _ => None,
    }
}

fn decode_member(v: &MpValue) -> Option<GroupMember> {
    match v {
        MpValue::Array(arr) => {
            let unit = arr.first().and_then(mp_to_string).unwrap_or_default();
            let name = arr.get(1).and_then(mp_to_string).unwrap_or_default();
            if unit.is_empty() && name.is_empty() {
                return None;
            }
            let short_name = arr
                .get(2)
                .and_then(mp_to_string)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| name.split('-').next().unwrap_or("").to_string());
            let mflags = arr.get(8).and_then(mp_to_i64).unwrap_or(1) as u32;
            Some(GroupMember {
                unit,
                name,
                short_name,
                subgroup: arr.get(3).and_then(mp_to_i64).unwrap_or(1).max(1) as i32,
                class_file: arr.get(4).and_then(mp_to_string).unwrap_or_default(),
                role: decode_role_enum(arr.get(5)),
                raid_role: decode_raid_role_enum(arr.get(6)),
                rank: arr.get(7).and_then(mp_to_i64).unwrap_or(0) as i32,
                online: (mflags & 1) != 0,
                dead: (mflags & 2) != 0,
                raid_target_icon: arr.get(9).and_then(mp_to_i64).unwrap_or(0).clamp(0, 8) as i32,
                guid: arr.get(10).and_then(mp_to_string).unwrap_or_default(),
            })
        }
        MpValue::Map(_) => {
            let unit = v.map_get("unit").and_then(mp_to_string).unwrap_or_default();
            let name = v.map_get("name").and_then(mp_to_string).unwrap_or_default();
            if unit.is_empty() && name.is_empty() {
                return None;
            }
            let short_name = v
                .map_get("short_name")
                .and_then(mp_to_string)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| name.split('-').next().unwrap_or("").to_string());
            Some(GroupMember {
                unit,
                name,
                short_name,
                subgroup: v.map_get("subgroup").and_then(mp_to_i64).unwrap_or(1).max(1) as i32,
                class_file: v
                    .map_get("class_file")
                    .and_then(mp_to_string)
                    .unwrap_or_default(),
                role: decode_role_enum(v.map_get("role")),
                raid_role: decode_raid_role_enum(v.map_get("raid_role")),
                rank: v.map_get("rank").and_then(mp_to_i64).unwrap_or(0) as i32,
                online: v.map_get("online").and_then(mp_to_bool).unwrap_or(true),
                dead: v.map_get("dead").and_then(mp_to_bool).unwrap_or(false),
                raid_target_icon: v
                    .map_get("raid_target_icon")
                    .and_then(mp_to_i64)
                    .unwrap_or(0)
                    .clamp(0, 8) as i32,
                guid: v.map_get("guid").and_then(mp_to_string).unwrap_or_default(),
            })
        }
        _ => None,
    }
}

/// Decode `Stream("domain.social", "roster")` payload (`{ r, f, s, t, m }`).
pub fn decode_roster_stream(v: &MpValue) -> Option<DecodedRosterStream> {
    if !matches!(v, MpValue::Map(_)) {
        return None;
    }
    let flags = v.map_get("f").and_then(mp_to_i64).unwrap_or(0) as u32;
    let roster_rev = v
        .map_get("r")
        .or_else(|| v.map_get("roster_rev"))
        .and_then(mp_to_i64)
        .unwrap_or(0)
        .max(0) as u64;
    let size = v
        .map_get("s")
        .or_else(|| v.map_get("size"))
        .and_then(mp_to_i64)
        .unwrap_or(0)
        .max(0) as i32;
    let updated_wow_ms = v
        .map_get("t")
        .or_else(|| v.map_get("updated_wow_ms"))
        .and_then(mp_to_i64)
        .unwrap_or(0);

    let mut members = Vec::new();
    if let Some(MpValue::Array(arr)) = v.map_get("m").or_else(|| v.map_get("members")) {
        for item in arr {
            if let Some(m) = decode_member(item) {
                members.push(m);
            }
        }
    }

    let has_f = v.map_get("f").is_some();
    Some(DecodedRosterStream {
        in_group: if has_f {
            (flags & 1) != 0
        } else {
            v.map_get("in_group").and_then(mp_to_bool).unwrap_or(!members.is_empty())
        },
        in_raid: if has_f {
            (flags & 2) != 0
        } else {
            v.map_get("in_raid").and_then(mp_to_bool).unwrap_or(false)
        },
        is_leader: if has_f {
            (flags & 4) != 0
        } else {
            v.map_get("is_leader").and_then(mp_to_bool).unwrap_or(false)
        },
        is_assistant: if has_f {
            (flags & 8) != 0
        } else {
            v.map_get("is_assistant")
                .and_then(mp_to_bool)
                .unwrap_or(false)
        },
        size,
        roster_rev,
        updated_wow_ms,
        members,
    })
}

fn parse_raid_icon(cell: Option<&str>) -> Option<i32> {
    let raw = cell?.trim();
    if raw.is_empty() {
        return None;
    }
    let val = raw.parse::<i32>().ok()?;
    (1..=8).contains(&val).then_some(val)
}

/// Decode `GlyphModule("dom_rt")` rows into a Secret-pierced unit -> icon (`1..=8`) map.
///
/// Row formats:
/// - `["p", player, party1, party2, party3, party4, "", ""]`
/// - `["r1".."r6", raid(k+1)..raid(k+7)]`
/// - `["tf", target, focus, solo_player, "", "", "", ""]`
pub fn decode_raid_targets_glyph(
    glyph_available: bool,
    module: Option<&GlyphModuleState>,
) -> Option<(BTreeMap<String, i32>, bool)> {
    if !glyph_available {
        return None;
    }
    let m = module?;
    let mut targets = BTreeMap::new();
    for row in &m.rows {
        let Some(tag) = row.first().and_then(|c| c.as_deref()).map(str::trim) else {
            continue;
        };
        if tag == "p" {
            const PARTY_UNITS: [&str; 5] = ["player", "party1", "party2", "party3", "party4"];
            for (idx, unit) in PARTY_UNITS.iter().enumerate() {
                if let Some(icon) = row.get(idx + 1).and_then(|c| parse_raid_icon(c.as_deref())) {
                    targets.insert((*unit).to_string(), icon);
                }
            }
        } else if let Some(chunk_str) = tag.strip_prefix('r') {
            if let Ok(chunk) = chunk_str.parse::<usize>() {
                if (1..=6).contains(&chunk) {
                    let base = (chunk - 1) * 7;
                    for j in 1..=7 {
                        let u_idx = base + j;
                        if u_idx > 40 {
                            break;
                        }
                        if let Some(icon) =
                            row.get(j).and_then(|c| parse_raid_icon(c.as_deref()))
                        {
                            targets.insert(format!("raid{u_idx}"), icon);
                        }
                    }
                }
            }
        } else if tag == "tf" {
            if let Some(icon) = row.get(1).and_then(|c| parse_raid_icon(c.as_deref())) {
                targets.insert("target".to_string(), icon);
            }
            if let Some(icon) = row.get(2).and_then(|c| parse_raid_icon(c.as_deref())) {
                targets.insert("focus".to_string(), icon);
            }
            if let Some(icon) = row.get(3).and_then(|c| parse_raid_icon(c.as_deref())) {
                targets.entry("player".to_string()).or_insert(icon);
            }
        }
    }
    Some((targets, m.complete))
}

fn marked_unit_priority(unit: &str) -> u8 {
    if unit.starts_with("boss") {
        5
    } else if unit == "target" {
        4
    } else if unit == "focus" {
        3
    } else if unit.starts_with("nameplate") {
        2
    } else {
        1
    }
}

/// Decode `GlyphModule("dom_rtm")` rows (`[icon, unit, name, flags, hp, hp_max]`) into
/// icon-deduplicated [`MarkedUnit`] entries covering marked bosses, trash mobs, target, and focus.
pub fn decode_marked_units_glyph(
    glyph_available: bool,
    module: Option<&GlyphModuleState>,
) -> Option<(Vec<MarkedUnit>, bool)> {
    if !glyph_available {
        return None;
    }
    let m = module?;
    let mut by_icon: BTreeMap<i32, MarkedUnit> = BTreeMap::new();
    for row in &m.rows {
        if row.len() < 4 {
            continue;
        }
        let Some(icon) = row.first().and_then(|c| parse_raid_icon(c.as_deref())) else {
            continue;
        };
        let unit = row
            .get(1)
            .and_then(|c| c.as_deref())
            .unwrap_or("")
            .trim()
            .to_string();
        if unit.is_empty() {
            continue;
        }
        let name = row
            .get(2)
            .and_then(|c| c.as_deref())
            .unwrap_or("")
            .trim()
            .to_string();
        let flags = row
            .get(3)
            .and_then(|c| c.as_deref())
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let hp = parse_int_or_none(row.get(4).and_then(|c| c.as_deref()));
        let hp_max = parse_int_or_none(row.get(5).and_then(|c| c.as_deref()));
        let candidate = MarkedUnit {
            icon,
            unit,
            name,
            hostile: (flags & 1) != 0,
            dead: (flags & 2) != 0,
            hp,
            hp_max,
        };
        let replace = match by_icon.get(&icon) {
            None => true,
            Some(prev) => {
                marked_unit_priority(&candidate.unit) > marked_unit_priority(&prev.unit)
                    || (marked_unit_priority(&candidate.unit) == marked_unit_priority(&prev.unit)
                        && prev.name.is_empty()
                        && !candidate.name.is_empty())
            }
        };
        if replace {
            by_icon.insert(icon, candidate);
        }
    }
    let mut out: Vec<MarkedUnit> = by_icon.into_values().collect();
    out.sort_by(|a, b| b.icon.cmp(&a.icon)); // Skull (8) -> Star (1)
    Some((out, m.complete))
}

/// Merge `State("group")`, `Stream("roster")`, `dom_rt`, and `dom_rtm` into [`GroupState`].
pub fn merge_group_state(
    base: Option<&GroupStateBase>,
    roster: Option<&DecodedRosterStream>,
    glyph_targets: Option<&(BTreeMap<String, i32>, bool)>,
    glyph_marked: Option<&(Vec<MarkedUnit>, bool)>,
) -> Option<GroupState> {
    if base.is_none() && roster.is_none() && glyph_targets.is_none() && glyph_marked.is_none() {
        return None;
    }

    let (in_group, in_raid, size, is_leader, is_assistant, roster_rev, updated_wow_ms) =
        match (base, roster) {
            (Some(b), Some(r)) if r.roster_rev >= b.roster_rev => (
                r.in_group,
                r.in_raid,
                r.size,
                r.is_leader,
                r.is_assistant,
                r.roster_rev,
                r.updated_wow_ms,
            ),
            (Some(b), _) => (
                b.in_group,
                b.in_raid,
                b.size,
                b.is_leader,
                b.is_assistant,
                b.roster_rev,
                b.updated_wow_ms,
            ),
            (None, Some(r)) => (
                r.in_group,
                r.in_raid,
                r.size,
                r.is_leader,
                r.is_assistant,
                r.roster_rev,
                r.updated_wow_ms,
            ),
            (None, None) => (false, false, 0, false, false, 0, 0),
        };

    let (mut members, roster_synced) = if !in_group {
        (Vec::new(), true)
    } else if let Some(r) = roster {
        (r.members.clone(), r.roster_rev >= roster_rev)
    } else {
        (Vec::new(), false)
    };

    let mut raid_targets = BTreeMap::new();
    if let Some((gt, complete)) = glyph_targets {
        for m in &mut members {
            if let Some(&icon) = gt.get(&m.unit) {
                m.raid_target_icon = icon;
            } else if *complete {
                m.raid_target_icon = 0;
            }
        }
        for (u, &icon) in gt {
            if (1..=8).contains(&icon) {
                raid_targets.insert(u.clone(), icon);
            }
        }
    }
    let mut marked_by_icon: BTreeMap<i32, MarkedUnit> = BTreeMap::new();
    for m in &members {
        if (1..=8).contains(&m.raid_target_icon) {
            raid_targets
                .entry(m.unit.clone())
                .or_insert(m.raid_target_icon);
            marked_by_icon.insert(
                m.raid_target_icon,
                MarkedUnit {
                    icon: m.raid_target_icon,
                    unit: m.unit.clone(),
                    name: m.name.clone(),
                    hostile: false,
                    dead: m.dead,
                    hp: None,
                    hp_max: None,
                },
            );
        }
    }
    if let Some((gm, _)) = glyph_marked {
        for mu in gm {
            if (1..=8).contains(&mu.icon) {
                raid_targets.entry(mu.unit.clone()).or_insert(mu.icon);
                // Keep roster member metadata if a friendly group member already owns this icon
                marked_by_icon.entry(mu.icon).or_insert_with(|| mu.clone());
            }
        }
    }
    let mut marked_units: Vec<MarkedUnit> = marked_by_icon.into_values().collect();
    marked_units.sort_by(|a, b| b.icon.cmp(&a.icon));

    Some(GroupState {
        in_group,
        in_raid,
        size,
        is_leader,
        is_assistant,
        roster_rev,
        roster_synced,
        updated_wow_ms,
        members,
        raid_targets,
        marked_units,
    })
}

pub fn decode_group_changed_event(v: &MpValue, seq: u16, lost: u16) -> GroupChangedEvent {
    GroupChangedEvent {
        in_group: v.map_get("in_group").and_then(mp_to_bool).unwrap_or(false),
        in_raid: v.map_get("in_raid").and_then(mp_to_bool).unwrap_or(false),
        size: v.map_get("size").and_then(mp_to_i64).unwrap_or(0).max(0) as i32,
        roster_rev: v
            .map_get("roster_rev")
            .and_then(mp_to_i64)
            .unwrap_or(0)
            .max(0) as u64,
        reason: v.map_get("reason").and_then(mp_to_string).unwrap_or_default(),
        wow_ms: v.map_get("wow_ms").and_then(mp_to_i64).unwrap_or(0),
        seq,
        lost,
    }
}

pub fn decode_raid_target_changed_event(
    v: &MpValue,
    seq: u16,
    lost: u16,
) -> RaidTargetChangedEvent {
    let mut targets = BTreeMap::new();
    if let Some(MpValue::Map(entries)) = v.map_get("targets") {
        for (k, val) in entries {
            if let (Some(unit), Some(icon)) = (mp_to_string(k), mp_to_i64(val)) {
                if !unit.is_empty() && (1..=8).contains(&icon) {
                    targets.insert(unit, icon as i32);
                }
            }
        }
    }
    RaidTargetChangedEvent {
        targets,
        wow_ms: v.map_get("wow_ms").and_then(mp_to_i64).unwrap_or(0),
        seq,
        lost,
    }
}

pub fn decode_ready_check_event(v: &MpValue, seq: u16, lost: u16) -> ReadyCheckEvent {
    let ready = match v.map_get("ready") {
        Some(MpValue::Null) | None => None,
        Some(other) => mp_to_bool(other),
    };
    ReadyCheckEvent {
        phase: v.map_get("phase").and_then(mp_to_string).unwrap_or_default(),
        initiator: v
            .map_get("initiator")
            .and_then(mp_to_string)
            .unwrap_or_default(),
        duration_sec: v
            .map_get("duration_sec")
            .and_then(mp_to_i64)
            .unwrap_or(0)
            .max(0) as i32,
        unit: v.map_get("unit").and_then(mp_to_string).unwrap_or_default(),
        name: v.map_get("name").and_then(mp_to_string).unwrap_or_default(),
        ready,
        wow_ms: v.map_get("wow_ms").and_then(mp_to_i64).unwrap_or(0),
        seq,
        lost,
    }
}
