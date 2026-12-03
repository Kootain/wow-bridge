use wb_proto::minipack::MpValue;
use wd_types::{InventoryChangedEvent, LootItemEvent, LootMoneyEvent, SummaryState};

use super::{mp_to_bool, mp_to_i64, mp_to_string};

/// Decode `State("domain.inventory", "summary")` (Plan A array + legacy map).
pub fn decode_summary(v: &MpValue) -> Option<SummaryState> {
    match v {
        MpValue::Array(arr) => {
            let flags = arr.get(5).and_then(mp_to_i64).unwrap_or(0) as u32;
            Some(SummaryState {
                copper: arr.first().and_then(mp_to_i64).unwrap_or(0),
                free_slots: arr.get(1).and_then(mp_to_i64).unwrap_or(0),
                total_slots: arr.get(2).and_then(mp_to_i64).unwrap_or(0),
                reagent_free: arr.get(3).and_then(mp_to_i64).unwrap_or(0),
                reagent_total: arr.get(4).and_then(mp_to_i64).unwrap_or(0),
                bank_open: (flags & 1) != 0,
                warband_bank_open: (flags & 2) != 0,
                guild_bank_open: (flags & 4) != 0,
            })
        }
        MpValue::Map(_) => Some(SummaryState {
            copper: v.map_get("copper").and_then(mp_to_i64).unwrap_or(0),
            free_slots: v.map_get("free_slots").and_then(mp_to_i64).unwrap_or(0),
            total_slots: v.map_get("total_slots").and_then(mp_to_i64).unwrap_or(0),
            reagent_free: v.map_get("reagent_free").and_then(mp_to_i64).unwrap_or(0),
            reagent_total: v.map_get("reagent_total").and_then(mp_to_i64).unwrap_or(0),
            bank_open: v.map_get("bank_open").and_then(mp_to_bool).unwrap_or(false),
            warband_bank_open: v
                .map_get("warband_bank_open")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            guild_bank_open: v
                .map_get("guild_bank_open")
                .and_then(mp_to_bool)
                .unwrap_or(false),
        }),
        _ => None,
    }
}

pub fn decode_inventory_changed_event(v: &MpValue, seq: u16, lost: u16) -> InventoryChangedEvent {
    InventoryChangedEvent {
        source: v.map_get("source").and_then(mp_to_string).unwrap_or_default(),
        revision: v.map_get("revision").and_then(mp_to_i64).unwrap_or(0),
        seq,
        lost,
    }
}

pub fn decode_loot_item_event(v: &MpValue, seq: u16, lost: u16) -> LootItemEvent {
    LootItemEvent {
        item_id: v.map_get("item_id").and_then(mp_to_i64).unwrap_or(0),
        count: v.map_get("count").and_then(mp_to_i64).unwrap_or(1),
        is_self: v.map_get("is_self").and_then(mp_to_bool).unwrap_or(true),
        raw_text: v
            .map_get("raw_text")
            .and_then(mp_to_string)
            .unwrap_or_default(),
        seq,
        lost,
    }
}

pub fn decode_loot_money_event(v: &MpValue, seq: u16, lost: u16) -> LootMoneyEvent {
    LootMoneyEvent {
        copper: v.map_get("copper").and_then(mp_to_i64).unwrap_or(0),
        raw_text: v
            .map_get("raw_text")
            .and_then(mp_to_string)
            .unwrap_or_default(),
        seq,
        lost,
    }
}
