use serde::{Deserialize, Serialize};

/// Decoded `inventory.summary` state from `State("domain.inventory", "summary")`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SummaryState {
    pub copper: i64,
    pub free_slots: i64,
    pub total_slots: i64,
    pub reagent_free: i64,
    pub reagent_total: i64,
    pub bank_open: bool,
    pub warband_bank_open: bool,
    pub guild_bank_open: bool,
}

impl SummaryState {
    pub fn gold(&self) -> f64 {
        self.copper as f64 / 10000.0
    }
}

/// Single occupied item slot inside a bag or bank container.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BagItem {
    pub bag: i32,
    pub slot: i32,
    pub item_id: i64,
    pub count: i64,
    pub quality: i32,
    pub ilvl: i32,
    pub bound: bool,
    pub locked: bool,
}

/// Response snapshot for `inventory.items` `bags.snapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BagSnapshot {
    pub revision: i64,
    pub bags: Vec<BagItem>,
}

/// Response snapshot for `inventory.items` `bank.snapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BankSnapshot {
    pub scope: String,
    pub items: Vec<BagItem>,
}

/// Single equipped item slot in `EquipmentSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EquipmentSlot {
    pub slot_id: i32,
    pub item_id: i64,
    pub ilvl: i32,
    pub durability: i32,
    pub max_durability: i32,
}

/// Response snapshot for `inventory.items` `equipment.snapshot`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EquipmentSnapshot {
    pub avg_ilvl: f64,
    pub equipped_ilvl: f64,
    pub slots: Vec<EquipmentSlot>,
}

/// Single currency balance entry returned by `currencies.list`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CurrencyEntry {
    pub id: i64,
    pub name: String,
    pub quantity: i64,
    pub max_qty: i64,
    pub weekly_earned: i64,
}

/// Decoded `inventory.changed` event.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InventoryChangedEvent {
    pub source: String,
    pub revision: i64,
    pub seq: u16,
    pub lost: u16,
}

/// Decoded `inventory.loot_item` event.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LootItemEvent {
    pub item_id: i64,
    pub count: i64,
    pub is_self: bool,
    pub raw_text: String,
    pub seq: u16,
    pub lost: u16,
}

/// Decoded `inventory.loot_money` event.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LootMoneyEvent {
    pub copper: i64,
    pub raw_text: String,
    pub seq: u16,
    pub lost: u16,
}
