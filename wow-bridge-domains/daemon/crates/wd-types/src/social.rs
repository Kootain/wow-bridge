use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

fn default_role_none() -> String {
    "NONE".to_string()
}

fn default_subgroup() -> i32 {
    1
}

/// Single member in a party or raid group (`social.group`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupMember {
    pub unit: String,
    pub name: String,
    pub short_name: String,
    #[serde(default = "default_subgroup")]
    pub subgroup: i32,
    pub class_file: String,
    #[serde(default = "default_role_none")]
    pub role: String,
    #[serde(default = "default_role_none")]
    pub raid_role: String,
    pub rank: i32,
    pub online: bool,
    pub dead: bool,
    pub raid_target_icon: i32,
    pub guid: String,
}

impl Default for GroupMember {
    fn default() -> Self {
        Self {
            unit: String::new(),
            name: String::new(),
            short_name: String::new(),
            subgroup: 1,
            class_file: String::new(),
            role: default_role_none(),
            raid_role: default_role_none(),
            rank: 0,
            online: true,
            dead: false,
            raid_target_icon: 0,
            guid: String::new(),
        }
    }
}

/// A currently marked unit (boss, trash mob, target/focus, or group member) carrying raid icon `1..=8`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MarkedUnit {
    pub icon: i32,
    pub unit: String,
    pub name: String,
    pub hostile: bool,
    pub dead: bool,
    pub hp: Option<i64>,
    pub hp_max: Option<i64>,
}

/// Unified read-only `social.group` state (combining `State("group")` + `Stream("roster")` + `dom_rt`/`dom_rtm` Glyph).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupState {
    pub in_group: bool,
    pub in_raid: bool,
    pub size: i32,
    pub is_leader: bool,
    pub is_assistant: bool,
    pub roster_rev: u64,
    pub roster_synced: bool,
    pub updated_wow_ms: i64,
    pub members: Vec<GroupMember>,
    pub raid_targets: BTreeMap<String, i32>,
    pub marked_units: Vec<MarkedUnit>,
}

/// Decoded `social.group_changed` event.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupChangedEvent {
    pub in_group: bool,
    pub in_raid: bool,
    pub size: i32,
    pub roster_rev: u64,
    pub reason: String,
    pub wow_ms: i64,
    pub seq: u16,
    pub lost: u16,
}

/// Decoded `social.raid_target_changed` event.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RaidTargetChangedEvent {
    pub targets: BTreeMap<String, i32>,
    pub wow_ms: i64,
    pub seq: u16,
    pub lost: u16,
}

/// Decoded `social.ready_check` event (`phase = "start" | "confirm" | "finished"`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadyCheckEvent {
    pub phase: String,
    pub initiator: String,
    pub duration_sec: i32,
    pub unit: String,
    pub name: String,
    pub ready: Option<bool>,
    pub wow_ms: i64,
    pub seq: u16,
    pub lost: u16,
}
