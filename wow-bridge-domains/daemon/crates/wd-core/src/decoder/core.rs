use std::collections::BTreeMap;

use wb_proto::minipack::MpValue;
use wd_types::{AppSummary, CoreAppChangedEvent, HubState, UiPanelsState};

use super::{as_str_list, decode_app_state, expand_grouped_caps, mp_to_bool, mp_to_i64, mp_to_string, mp_to_u32};

/// Parsed fields from `State("domain.core", "hub")`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedHubBase {
    pub schema_ver: u32,
    pub character: String,
    pub realm: String,
    pub combat: bool,
    pub ui: UiPanelsState,
    pub inline_loaded_domains: Option<Vec<String>>,
    pub inline_active_caps: Option<Vec<String>>,
    pub inline_apps: Option<BTreeMap<String, AppSummary>>,
}

/// Parsed fields from `Stream("domain.core", "registry")` or legacy `State("caps")`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DecodedRegistry {
    pub loaded_domains: Vec<String>,
    pub active_caps: Vec<String>,
    pub apps: BTreeMap<String, AppSummary>,
}

pub fn decode_ui_mask(flags: u32) -> UiPanelsState {
    UiPanelsState {
        ah: (flags & 2) != 0,
        mail: (flags & 4) != 0,
        bank: (flags & 8) != 0,
        warband_bank: (flags & 16) != 0,
        guild_bank: (flags & 32) != 0,
        merchant: (flags & 64) != 0,
        profession: (flags & 128) != 0,
        trade: (flags & 256) != 0,
    }
}

fn decode_ui_map(v: &MpValue) -> UiPanelsState {
    UiPanelsState {
        ah: v.map_get("ah").and_then(mp_to_bool).unwrap_or(false),
        mail: v.map_get("mail").and_then(mp_to_bool).unwrap_or(false),
        bank: v.map_get("bank").and_then(mp_to_bool).unwrap_or(false),
        warband_bank: v
            .map_get("warband_bank")
            .and_then(mp_to_bool)
            .unwrap_or(false),
        guild_bank: v
            .map_get("guild_bank")
            .and_then(mp_to_bool)
            .unwrap_or(false),
        merchant: v.map_get("merchant").and_then(mp_to_bool).unwrap_or(false),
        profession: v
            .map_get("profession")
            .and_then(mp_to_bool)
            .unwrap_or(false),
        trade: v.map_get("trade").and_then(mp_to_bool).unwrap_or(false),
    }
}

pub fn decode_apps_map(v: &MpValue) -> BTreeMap<String, AppSummary> {
    let mut out = BTreeMap::new();
    let MpValue::Map(pairs) = v else {
        return out;
    };
    for (k, info) in pairs {
        let Some(app_id) = mp_to_string(k) else {
            continue;
        };
        let summary = match info {
            MpValue::Map(_) => {
                let state = info
                    .map_get("state")
                    .map(decode_app_state)
                    .unwrap_or_else(|| "STOPPED".to_string());
                let deps_ok = info
                    .map_get("deps_ok")
                    .and_then(mp_to_bool)
                    .unwrap_or(state != "MISSING_DEPS");
                AppSummary { state, deps_ok }
            }
            other => {
                let state = decode_app_state(other);
                let deps_ok = state != "MISSING_DEPS";
                AppSummary { state, deps_ok }
            }
        };
        out.insert(app_id, summary);
    }
    out
}

/// Decode `State("domain.core", "hub")` supporting both Plan A positional array
/// `[schema_ver, character, realm, flags_mask]` and legacy map format.
pub fn decode_hub_base(v: &MpValue) -> Option<DecodedHubBase> {
    match v {
        MpValue::Array(arr) => {
            let schema_ver = arr.first().and_then(mp_to_u32).unwrap_or(1);
            let character = arr.get(1).and_then(mp_to_string).unwrap_or_default();
            let realm = arr.get(2).and_then(mp_to_string).unwrap_or_default();
            let flags = arr.get(3).and_then(mp_to_i64).unwrap_or(0) as u32;
            Some(DecodedHubBase {
                schema_ver,
                character,
                realm,
                combat: (flags & 1) != 0,
                ui: decode_ui_mask(flags),
                inline_loaded_domains: None,
                inline_active_caps: None,
                inline_apps: None,
            })
        }
        MpValue::Map(_) => {
            let schema_ver = v.map_get("schema_ver").and_then(mp_to_u32).unwrap_or(1);
            let character = v
                .map_get("character")
                .and_then(mp_to_string)
                .unwrap_or_default();
            let realm = v.map_get("realm").and_then(mp_to_string).unwrap_or_default();
            let combat = v.map_get("combat").and_then(mp_to_bool).unwrap_or(false);
            let ui = v
                .map_get("ui")
                .map(decode_ui_map)
                .unwrap_or_default();
            let inline_loaded_domains = v.map_get("loaded_domains").and_then(as_str_list);
            let inline_active_caps = v.map_get("active_caps").and_then(expand_grouped_caps);
            let inline_apps = v.map_get("apps").map(decode_apps_map);
            Some(DecodedHubBase {
                schema_ver,
                character,
                realm,
                combat,
                ui,
                inline_loaded_domains,
                inline_active_caps,
                inline_apps,
            })
        }
        _ => None,
    }
}

/// Decode `Stream("domain.core", "registry", mode=Latest)`.
pub fn decode_registry_stream(v: &MpValue) -> Option<DecodedRegistry> {
    if !matches!(v, MpValue::Map(_)) {
        return None;
    }
    let loaded_domains = v.map_get("d").and_then(as_str_list).unwrap_or_default();
    let active_caps = v
        .map_get("c")
        .and_then(expand_grouped_caps)
        .unwrap_or_default();
    let apps = v.map_get("a").map(decode_apps_map).unwrap_or_default();
    Some(DecodedRegistry {
        loaded_domains,
        active_caps,
        apps,
    })
}

/// Decode legacy `State("domain.core", "caps")` (`{ "d": [...], "c": {...} }`).
pub fn decode_legacy_caps(v: &MpValue) -> Option<(Vec<String>, Vec<String>)> {
    if !matches!(v, MpValue::Map(_)) {
        return None;
    }
    let loaded = v.map_get("d").and_then(as_str_list).unwrap_or_default();
    let active = v
        .map_get("c")
        .and_then(expand_grouped_caps)
        .unwrap_or_default();
    Some((loaded, active))
}

/// Merge `State("hub")` with `Stream("registry")` (or legacy `caps`/`apps`/inline fields).
pub fn merge_hub_state(
    base: Option<&DecodedHubBase>,
    registry: Option<&DecodedRegistry>,
    legacy_caps: Option<&(Vec<String>, Vec<String>)>,
    legacy_apps: Option<&BTreeMap<String, AppSummary>>,
) -> Option<HubState> {
    if base.is_none() && registry.is_none() {
        return None;
    }

    let (schema_ver, character, realm, combat, ui) = match base {
        Some(b) => (
            b.schema_ver,
            b.character.clone(),
            b.realm.clone(),
            b.combat,
            b.ui,
        ),
        None => (1, String::new(), String::new(), false, UiPanelsState::default()),
    };

    let (loaded_domains, active_caps, apps) = if let Some(reg) = registry {
        (
            reg.loaded_domains.clone(),
            reg.active_caps.clone(),
            reg.apps.clone(),
        )
    } else {
        let apps = legacy_apps
            .cloned()
            .or_else(|| base.and_then(|b| b.inline_apps.clone()))
            .unwrap_or_default();
        let (loaded, active) = if let Some((l, a)) = legacy_caps {
            (l.clone(), a.clone())
        } else {
            (
                base.and_then(|b| b.inline_loaded_domains.clone())
                    .unwrap_or_default(),
                base.and_then(|b| b.inline_active_caps.clone())
                    .unwrap_or_default(),
            )
        };
        (loaded, active, apps)
    };

    Some(HubState {
        schema_ver,
        character,
        realm,
        combat,
        ui,
        loaded_domains,
        apps,
        active_caps,
    })
}

/// Decode `Event("domain.core", "app.changed")`.
pub fn decode_app_changed_event(v: &MpValue, seq: u16, lost: u16) -> CoreAppChangedEvent {
    CoreAppChangedEvent {
        app_id: v.map_get("app_id").and_then(mp_to_string).unwrap_or_default(),
        from: v.map_get("from").and_then(mp_to_string).unwrap_or_default(),
        to: v.map_get("to").and_then(mp_to_string).unwrap_or_default(),
        reason: v.map_get("reason").and_then(mp_to_string).unwrap_or_default(),
        error: v.map_get("error").and_then(mp_to_string).unwrap_or_default(),
        seq,
        lost,
    }
}
