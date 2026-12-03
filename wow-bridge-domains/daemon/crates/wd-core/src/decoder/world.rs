use wb_proto::minipack::MpValue;
use wd_types::{NavState, ZoneState};

use super::{mp_to_bool, mp_to_i64, mp_to_string};

fn decode_instance_type(v: Option<&MpValue>) -> String {
    match v {
        Some(MpValue::UInt(0)) => "none".to_string(),
        Some(MpValue::UInt(1)) => "party".to_string(),
        Some(MpValue::UInt(2)) => "raid".to_string(),
        Some(MpValue::UInt(3)) => "pvp".to_string(),
        Some(MpValue::UInt(4)) => "arena".to_string(),
        Some(MpValue::UInt(5)) => "scenario".to_string(),
        Some(MpValue::UInt(6)) => "neighborhood".to_string(),
        Some(MpValue::Str(s)) => s.clone(),
        _ => "none".to_string(),
    }
}

/// Decode `State("domain.world", "zone")` (Plan A array + legacy map).
pub fn decode_zone(v: &MpValue) -> Option<ZoneState> {
    match v {
        MpValue::Array(arr) => {
            let flags = arr.get(6).and_then(mp_to_i64).unwrap_or(0) as u32;
            Some(ZoneState {
                map_id: arr.first().and_then(mp_to_i64).unwrap_or(0),
                zone: arr.get(1).and_then(mp_to_string).unwrap_or_default(),
                subzone: arr.get(2).and_then(mp_to_string).unwrap_or_default(),
                instance_name: arr.get(3).and_then(mp_to_string).unwrap_or_default(),
                instance_type: decode_instance_type(arr.get(4)),
                difficulty_id: arr.get(5).and_then(mp_to_i64).unwrap_or(0),
                resting: (flags & 1) != 0,
                indoors: (flags & 2) != 0,
            })
        }
        MpValue::Map(_) => Some(ZoneState {
            map_id: v.map_get("map_id").and_then(mp_to_i64).unwrap_or(0),
            zone: v.map_get("zone").and_then(mp_to_string).unwrap_or_default(),
            subzone: v
                .map_get("subzone")
                .and_then(mp_to_string)
                .unwrap_or_default(),
            instance_name: v
                .map_get("instance_name")
                .and_then(mp_to_string)
                .unwrap_or_default(),
            instance_type: decode_instance_type(v.map_get("instance_type")),
            difficulty_id: v.map_get("difficulty_id").and_then(mp_to_i64).unwrap_or(0),
            resting: v.map_get("resting").and_then(mp_to_bool).unwrap_or(false),
            indoors: v.map_get("indoors").and_then(mp_to_bool).unwrap_or(false),
        }),
        _ => None,
    }
}

/// Decode `State("domain.world", "nav")` (Plan A array + legacy map).
pub fn decode_nav(v: &MpValue) -> Option<NavState> {
    match v {
        MpValue::Array(arr) => {
            let raw_x = arr.first().and_then(mp_to_i64).unwrap_or(-1);
            let raw_y = arr.get(1).and_then(mp_to_i64).unwrap_or(-1);
            let raw_f = arr.get(2).and_then(mp_to_i64).unwrap_or(-1);
            let raw_s = arr.get(3).and_then(mp_to_i64).unwrap_or(0);
            let flags = arr.get(4).and_then(mp_to_i64).unwrap_or(0) as u32;
            Some(NavState {
                pos_x: (raw_x >= 0).then_some(raw_x as f64 / 100.0),
                pos_y: (raw_y >= 0).then_some(raw_y as f64 / 100.0),
                facing: (raw_f >= 0).then_some(raw_f as f64 / 1000.0),
                speed: raw_s as f64 / 10.0,
                moving: (flags & 1) != 0,
                mounted: (flags & 2) != 0,
                flying: (flags & 4) != 0,
                skyriding: (flags & 8) != 0,
                swimming: (flags & 16) != 0,
                falling: (flags & 32) != 0,
            })
        }
        MpValue::Map(_) => {
            let raw_x = v.map_get("pos_x").and_then(mp_to_i64).unwrap_or(-1);
            let raw_y = v.map_get("pos_y").and_then(mp_to_i64).unwrap_or(-1);
            let raw_f = v.map_get("facing").and_then(mp_to_i64).unwrap_or(-1);
            let raw_s = v.map_get("speed").and_then(mp_to_i64).unwrap_or(0);
            Some(NavState {
                pos_x: (raw_x >= 0).then_some(raw_x as f64 / 100.0),
                pos_y: (raw_y >= 0).then_some(raw_y as f64 / 100.0),
                facing: (raw_f >= 0).then_some(raw_f as f64 / 1000.0),
                speed: raw_s as f64 / 10.0,
                moving: v.map_get("moving").and_then(mp_to_bool).unwrap_or(false),
                mounted: v.map_get("mounted").and_then(mp_to_bool).unwrap_or(false),
                flying: v.map_get("flying").and_then(mp_to_bool).unwrap_or(false),
                skyriding: v.map_get("skyriding").and_then(mp_to_bool).unwrap_or(false),
                swimming: v.map_get("swimming").and_then(mp_to_bool).unwrap_or(false),
                falling: v.map_get("falling").and_then(mp_to_bool).unwrap_or(false),
            })
        }
        _ => None,
    }
}
