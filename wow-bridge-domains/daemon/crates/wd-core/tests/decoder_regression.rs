//! Suite 1: Comprehensive regression tests for all 4+1 domain decoders (Plan A+B, legacy Map,
//! empty Lua tables, Glyph tables, tri-state completeness, duration parser, and epoch reset).

use std::collections::BTreeMap;

use wb_proto::minipack::{self, MpValue};
use wb_types::ipc::{GlyphModuleState, StateSlotEntry};
use wb_types::proto::CodecKind;
use wd_core::decoder::auction::decode_auction_status;
use wd_core::decoder::combat::{
    decode_auras, decode_casting, decode_cooldowns, decode_vitals, decode_vitals_meta,
};
use wd_core::decoder::core::{decode_hub_base, decode_registry_stream, merge_hub_state};
use wd_core::decoder::inventory::decode_summary;
use wd_core::decoder::world::{decode_nav, decode_zone};
use wd_core::decoder::{
    as_str_list, expand_grouped_caps, json_to_mp, mp_to_json, parse_duration_text,
    parse_int_or_none,
};
use wd_core::{CapMask, DomainStore};
use wd_types::AuctionMarketHouse;

fn mp_slot(ns: &str, name: &str, val: &MpValue) -> StateSlotEntry {
    StateSlotEntry {
        ns: ns.to_string(),
        name: name.to_string(),
        ns_id: 1,
        slot_id: 1,
        codec: CodecKind::MiniPack,
        payload: minipack::encode(val, true),
    }
}

fn glyph_mod(complete: bool, rows: &[&[&str]]) -> GlyphModuleState {
    GlyphModuleState {
        complete,
        rows: rows
            .iter()
            .map(|r| {
                r.iter()
                    .map(|&cell| {
                        if cell.is_empty() {
                            None
                        } else {
                            Some(cell.to_string())
                        }
                    })
                    .collect()
            })
            .collect(),
    }
}

#[test]
fn parse_duration_and_int_edge_cases() {
    assert_eq!(parse_duration_text(Some("27 m")), Some(1620.0));
    assert_eq!(parse_duration_text(Some("8.5s")), Some(8.5));
    assert_eq!(parse_duration_text(Some("1 h")), Some(3600.0));
    assert_eq!(parse_duration_text(Some("<1m")), Some(60.0));
    assert_eq!(parse_duration_text(Some("< 1 m")), Some(60.0));
    assert_eq!(parse_duration_text(Some("12")), Some(12.0));
    assert_eq!(parse_duration_text(Some("2.5m")), Some(150.0));
    assert_eq!(parse_duration_text(Some("1.5d")), Some(129_600.0));
    assert_eq!(parse_duration_text(Some("  ")), None);
    assert_eq!(parse_duration_text(Some("")), None);
    assert_eq!(parse_duration_text(None), None);
    assert_eq!(parse_duration_text(Some("abc")), None);
    assert_eq!(parse_duration_text(Some("-5s")), None);
    assert_eq!(parse_duration_text(Some("10ms")), None);

    assert_eq!(parse_int_or_none(Some("250,000")), Some(250_000));
    assert_eq!(parse_int_or_none(Some("  42 ")), Some(42));
    assert_eq!(parse_int_or_none(Some("12.9")), Some(12));
    assert_eq!(parse_int_or_none(Some("")), None);
    assert_eq!(parse_int_or_none(Some("?")), None);
    assert_eq!(parse_int_or_none(None), None);
}

#[test]
fn empty_lua_tables_decode_as_empty_collections() {
    // MiniPack encodes Lua `{}` as either empty Map or empty Array.
    assert_eq!(as_str_list(&MpValue::Map(vec![])), Some(vec![]));
    assert_eq!(as_str_list(&MpValue::Array(vec![])), Some(vec![]));
    assert_eq!(expand_grouped_caps(&MpValue::Map(vec![])), Some(vec![]));
    assert_eq!(expand_grouped_caps(&MpValue::Array(vec![])), Some(vec![]));

    // Numeric-keyed sequential map {1: "combat", 2: "world"}
    let seq_map = MpValue::Map(vec![
        (MpValue::UInt(2), MpValue::Str("world".into())),
        (MpValue::UInt(1), MpValue::Str("combat".into())),
    ]);
    assert_eq!(as_str_list(&seq_map), Some(vec!["combat".into(), "world".into()]));

    // Grouped caps with an empty domain list `{ "combat": {}, "world": ["nav"] }`
    let grouped = MpValue::Map(vec![
        (MpValue::Str("combat".into()), MpValue::Map(vec![])),
        (
            MpValue::Str("world".into()),
            MpValue::Array(vec![MpValue::Str("nav".into())]),
        ),
    ]);
    assert_eq!(expand_grouped_caps(&grouped), Some(vec!["world.nav".into()]));
}

#[test]
fn core_plan_a_and_b_and_legacy_map_decoding() {
    // Plan A hub array: [schema_ver, char, realm, flags(combat=1 | ah=2 | bank=8 | trade=256)]
    let hub_arr = MpValue::Array(vec![
        MpValue::UInt(1),
        MpValue::Str("Kootain".into()),
        MpValue::Str("Illidan".into()),
        MpValue::UInt(1 | 2 | 8 | 256),
    ]);
    let base = decode_hub_base(&hub_arr).expect("plan A hub");

    // Plan B Stream("registry")
    let reg_mp = MpValue::Map(vec![
        (
            MpValue::Str("d".into()),
            MpValue::Array(vec![MpValue::Str("combat".into()), MpValue::Str("world".into())]),
        ),
        (
            MpValue::Str("c".into()),
            MpValue::Map(vec![
                (
                    MpValue::Str("combat".into()),
                    MpValue::Array(vec![MpValue::Str("vitals".into()), MpValue::Str("casting".into())]),
                ),
                (
                    MpValue::Str("world".into()),
                    MpValue::Array(vec![MpValue::Str("nav".into())]),
                ),
            ]),
        ),
        (
            MpValue::Str("a".into()),
            MpValue::Map(vec![
                (MpValue::Str("demo.phase1".into()), MpValue::UInt(1)),
                (MpValue::Str("demo.missing".into()), MpValue::UInt(4)),
                (MpValue::Str("demo.err".into()), MpValue::UInt(5)),
            ]),
        ),
    ]);
    let reg = decode_registry_stream(&reg_mp).expect("registry stream");
    let hub = merge_hub_state(Some(&base), Some(&reg), None, None).expect("merged hub");
    assert_eq!(hub.character, "Kootain");
    assert_eq!(hub.realm, "Illidan");
    assert!(hub.combat);
    assert!(hub.ui.ah && hub.ui.bank && hub.ui.trade && !hub.ui.mail);
    assert_eq!(hub.loaded_domains, vec!["combat", "world"]);
    assert_eq!(
        hub.active_caps,
        vec!["combat.casting", "combat.vitals", "world.nav"]
    );
    assert_eq!(hub.apps["demo.phase1"].state, "RUNNING");
    assert!(hub.apps["demo.phase1"].deps_ok);
    assert_eq!(hub.apps["demo.missing"].state, "MISSING_DEPS");
    assert!(!hub.apps["demo.missing"].deps_ok);
    assert_eq!(hub.apps["demo.err"].state, "ERROR");

    // Legacy map hub with empty active_caps `{}`
    let legacy_hub = MpValue::Map(vec![
        (MpValue::Str("character".into()), MpValue::Str("Legacy".into())),
        (MpValue::Str("realm".into()), MpValue::Str("Area52".into())),
        (MpValue::Str("combat".into()), MpValue::Bool(false)),
        (
            MpValue::Str("ui".into()),
            MpValue::Map(vec![(MpValue::Str("mail".into()), MpValue::Bool(true))]),
        ),
        (
            MpValue::Str("loaded_domains".into()),
            MpValue::Array(vec![MpValue::Str("inventory".into())]),
        ),
        (MpValue::Str("active_caps".into()), MpValue::Map(vec![])),
    ]);
    let legacy_base = decode_hub_base(&legacy_hub).expect("legacy hub");
    let merged_legacy = merge_hub_state(Some(&legacy_base), None, None, None).unwrap();
    assert_eq!(merged_legacy.character, "Legacy");
    assert!(merged_legacy.ui.mail);
    assert!(merged_legacy.active_caps.is_empty());
}

#[test]
fn combat_vitals_auras_casting_cooldowns_decoding() {
    // Vitals Plan A + dom_v merge + fallback maxes
    let meta_arr = MpValue::Array(vec![
        MpValue::UInt(1 | 4 | 16), // combat | target_exists | target_hostile
        MpValue::UInt(3),          // power_type = energy
        MpValue::UInt(500_000),    // player_hp_max
        MpValue::UInt(100),        // player_power_max
        MpValue::UInt(900_000),    // target_hp_max
    ]);
    let meta = decode_vitals_meta(&meta_arr).unwrap();
    let dom_v = glyph_mod(
        true,
        &[
            &["p", "250,000", "", "80", ""],
            &["t", "450,000", "", "0", "0"],
        ],
    );
    let vitals = decode_vitals(Some(&meta), true, Some(&dom_v));
    assert!(vitals.available && vitals.complete);
    assert!(vitals.combat && vitals.target_exists && vitals.target_hostile);
    assert_eq!(vitals.player.hp, Some(250_000));
    assert_eq!(vitals.player.hp_max, Some(500_000));
    assert_eq!(vitals.player.power, Some(80));
    assert_eq!(vitals.player.power_max, Some(100));
    assert_eq!(vitals.target.unwrap().hp_max, Some(900_000));
    assert!(vitals.focus.is_none());

    // Incomplete glyph marks complete=false while available=true
    let dom_v_inc = glyph_mod(false, &[&["p", "100", "200", "50", "100"]]);
    let v_inc = decode_vitals(Some(&meta), true, Some(&dom_v_inc));
    assert!(v_inc.available && !v_inc.complete);

    // Unavailable glyph marks both false
    let v_unavail = decode_vitals(Some(&meta), false, Some(&dom_v));
    assert!(!v_unavail.available && !v_unavail.complete);

    // Auras tri-state
    let pb = glyph_mod(true, &[&["奥术智慧", "1", "45m"], &["燃烧", "", "8.5s"]]);
    let pd = glyph_mod(false, &[&["烈焰震击", "2", "<1m"]]);
    let tb = glyph_mod(true, &[]);
    let td = glyph_mod(true, &[]);
    let auras = decode_auras(true, Some(&pb), Some(&pd), Some(&tb), Some(&td), None);
    assert!(auras.available);
    assert!(!auras.complete); // pd is incomplete
    assert!(auras.player_buffs.complete);
    assert_eq!(auras.player_buffs.entries.len(), 2);
    assert_eq!(auras.player_buffs.entries[0].remaining_sec, Some(2700.0));
    assert_eq!(auras.player_buffs.entries[1].remaining_sec, Some(8.5));
    assert!(!auras.player_debuffs.complete);
    assert_eq!(auras.player_debuffs.entries[0].remaining_sec, Some(60.0));

    // Casting Plan A & legacy map (short keys + full keys)
    let cast_arr = MpValue::Array(vec![
        MpValue::UInt(1 | 8 | 64), // casting | not_interruptible | target_channeling
        MpValue::UInt(133),
        MpValue::Str("火球术".into()),
        MpValue::UInt(1000),
        MpValue::UInt(2500),
        MpValue::UInt(99),
        MpValue::Str("引导".into()),
    ]);
    let cast = decode_casting(&cast_arr).unwrap();
    assert!(cast.casting && cast.not_interruptible && cast.target_channeling);
    assert_eq!(cast.spell_id, 133);
    assert_eq!(cast.duration_ms(), 1500);
    assert_eq!(cast.target_spell_name, "引导");

    let cast_short_map = MpValue::Map(vec![
        (MpValue::Str("ch".into()), MpValue::Bool(true)),
        (MpValue::Str("sid".into()), MpValue::UInt(5143)),
        (MpValue::Str("sn".into()), MpValue::Str("Arcane Missiles".into())),
    ]);
    let cast2 = decode_casting(&cast_short_map).unwrap();
    assert!(cast2.channeling && cast2.is_busy() && cast2.spell_id == 5143);

    // Cooldowns 4-column and legacy 3-column
    let cd4 = glyph_mod(
        true,
        &[
            &["gcd", "GCD", "1.1s", ""],
            &["190319", "燃烧", "1.5m", "1"],
        ],
    );
    let cds = decode_cooldowns(true, Some(&cd4));
    assert!(cds.available && cds.complete);
    assert_eq!(cds.gcd_remaining_sec, Some(1.1));
    assert_eq!(cds.spells.len(), 1);
    assert_eq!(cds.spells[0].spell_id, Some(190319));
    assert_eq!(cds.spells[0].remaining_sec, Some(90.0));
    assert_eq!(cds.spells[0].charges, Some(1));

    let cd3 = glyph_mod(true, &[&["gcd", "0.8s", ""], &["2139", "24s", ""]]);
    let cds3 = decode_cooldowns(true, Some(&cd3));
    assert_eq!(cds3.gcd_remaining_sec, Some(0.8));
    assert_eq!(cds3.spells[0].spell_id, Some(2139));
    assert_eq!(cds3.spells[0].remaining_sec, Some(24.0));
}

#[test]
fn world_inventory_auction_decoding() {
    // World zone Plan A + Map
    let zone_arr = MpValue::Array(vec![
        MpValue::UInt(1454),
        MpValue::Str("奥格瑞玛".into()),
        MpValue::Str("力量谷".into()),
        MpValue::Str("卡利姆多".into()),
        MpValue::UInt(1), // party
        MpValue::UInt(2),
        MpValue::UInt(1 | 2), // resting | indoors
    ]);
    let z = decode_zone(&zone_arr).unwrap();
    assert_eq!(z.map_id, 1454);
    assert_eq!(z.instance_type, "party");
    assert!(z.resting && z.indoors);

    // World nav Plan A with negative sentinel -> None
    let nav_arr = MpValue::Array(vec![
        MpValue::int(-1),
        MpValue::UInt(6320),
        MpValue::UInt(3142),
        MpValue::UInt(70),
        MpValue::UInt(1 | 2 | 8), // moving | mounted | skyriding
    ]);
    let n = decode_nav(&nav_arr).unwrap();
    assert_eq!(n.pos_x, None);
    assert_eq!(n.pos_y, Some(63.2));
    assert_eq!(n.facing, Some(3.142));
    assert_eq!(n.speed, 7.0);
    assert!(n.moving && n.mounted && n.skyriding && !n.flying);

    // Inventory summary Plan A
    let sum_arr = MpValue::Array(vec![
        MpValue::UInt(123_456),
        MpValue::UInt(14),
        MpValue::UInt(120),
        MpValue::UInt(4),
        MpValue::UInt(32),
        MpValue::UInt(1 | 4), // bank_open | guild_bank_open
    ]);
    let s = decode_summary(&sum_arr).unwrap();
    assert_eq!(s.copper, 123_456);
    assert!(s.bank_open && !s.warband_bank_open && s.guild_bank_open);

    // Auction status: Phase 1 2-element shell
    let ah_shell = MpValue::Array(vec![MpValue::UInt(1 | 8), MpValue::UInt(12)]);
    let a1 = decode_auction_status(&ah_shell).unwrap();
    assert!(a1.open && !a1.busy && a1.implemented && a1.owned_count == 12);

    // Auction status: full 10-element wire format
    let ah_full = MpValue::Array(vec![
        MpValue::UInt(1 | 2 | 8 | 32), // open | busy | watching | replicate_ready
        MpValue::UInt(5),
        MpValue::UInt(900),
        MpValue::UInt(20),
        MpValue::UInt(4),
        MpValue::UInt(2),
        MpValue::UInt(1),
        MpValue::UInt(2),
        MpValue::UInt(100),
        MpValue::UInt(500),
    ]);
    let a2 = decode_auction_status(&ah_full).unwrap();
    assert!(a2.open && a2.busy && a2.implemented && a2.watching && a2.replicate_ready);
    assert_eq!(a2.replicate_cd_sec, 900);
    assert_eq!(a2.dump_processed, 100);
    assert_eq!(a2.dump_total, 500);
    assert_eq!(a2.market_house, None);
}

#[test]
fn auction_market_house_distinguishes_unknown_from_legacy_absence() {
    use AuctionMarketHouse::{Alliance, Horde, Neutral, Unknown};

    let mut state = vec![MpValue::UInt(0); 11];
    state[0] = MpValue::UInt(1);
    for (code, expected, serialized) in [
        (0, Unknown, "unknown"),
        (1, Alliance, "alliance"),
        (2, Horde, "horde"),
        (3, Neutral, "neutral"),
        (123, Unknown, "unknown"),
    ] {
        state[10] = MpValue::UInt(code);
        let decoded = decode_auction_status(&MpValue::Array(state.clone())).unwrap();
        assert_eq!(decoded.market_house, Some(expected));
        assert_eq!(
            serde_json::to_value(decoded).unwrap()["market_house"],
            serialized
        );
    }

    state[0] = MpValue::UInt(0);
    state[10] = MpValue::UInt(2);
    let closed = decode_auction_status(&MpValue::Array(state.clone())).unwrap();
    assert_eq!(closed.market_house, Some(Unknown));

    state.pop();
    let legacy = decode_auction_status(&MpValue::Array(state)).unwrap();
    assert_eq!(legacy.market_house, None);
    assert!(serde_json::to_value(legacy)
        .unwrap()
        .get("market_house")
        .is_none());

    let named = MpValue::Map(vec![
        (MpValue::Str("open".into()), MpValue::Bool(true)),
        (
            MpValue::Str("market_house".into()),
            MpValue::Str("neutral".into()),
        ),
    ]);
    assert_eq!(
        decode_auction_status(&named).unwrap().market_house,
        Some(Neutral)
    );
}

#[test]
fn auction_session_distinguishes_closed_from_legacy_absence() {
    let mut state = vec![MpValue::UInt(0); 11];
    state[0] = MpValue::UInt(1);
    state[10] = MpValue::UInt(2);
    let legacy = decode_auction_status(&MpValue::Array(state.clone())).unwrap();
    assert_eq!(legacy.auction_session, None);
    assert!(serde_json::to_value(legacy)
        .unwrap()
        .get("auction_session")
        .is_none());

    state.push(MpValue::UInt(41));
    let opened = decode_auction_status(&MpValue::Array(state.clone())).unwrap();
    assert_eq!(opened.market_house, Some(AuctionMarketHouse::Horde));
    assert_eq!(opened.auction_session, Some(41));
    assert_eq!(serde_json::to_value(opened).unwrap()["auction_session"], 41);

    state[0] = MpValue::UInt(0);
    let closed = decode_auction_status(&MpValue::Array(state)).unwrap();
    assert_eq!(closed.auction_session, Some(0));

    let named = MpValue::Map(vec![
        (MpValue::Str("open".into()), MpValue::Bool(true)),
        (MpValue::Str("auction_session".into()), MpValue::UInt(42)),
    ]);
    assert_eq!(
        decode_auction_status(&named).unwrap().auction_session,
        Some(42)
    );
}

#[test]
fn auction_timer_is_published_by_the_passive_state_store() {
    let mut state = vec![MpValue::UInt(0); 12];
    let legacy = decode_auction_status(&MpValue::Array(state.clone())).unwrap();
    assert!(serde_json::to_value(legacy)
        .unwrap()
        .get("dump_schedule")
        .is_none());

    // The saved timer is available with the auction house closed as well.
    let saved_schedule = serde_json::json!({
        "owner": "collector-1",
        "enabled": true,
        "mode": "raw",
        "running": false,
        "finishing_in_flight": false,
        "interval_seconds": 930,
        "revision": 84020,
        "next_due_at": 1800000000,
        "last_dump_at": 1799999070,
        "last_error": "AH closed",
    });
    state.push(json_to_mp(&saved_schedule));
    let mut store = DomainStore::new();
    let delta =
        store.apply_state_slots(&[mp_slot("domain.auction", "status", &MpValue::Array(state))]);
    assert!(delta.changed.contains(CapMask::AUCTION_STATUS));
    let snapshot = store.build_snapshot(CapMask::AUCTION_STATUS);
    let status = snapshot.auction.unwrap().status.unwrap();
    assert!(!status.open);
    assert_eq!(
        serde_json::to_value(status).unwrap()["dump_schedule"],
        saved_schedule
    );
}

#[test]
fn domain_store_ignores_unresolved_ns_and_resets_on_epoch() {
    let mut store = DomainStore::new();

    // Pre-manifest numeric ns must be safely ignored.
    let unresolved = StateSlotEntry {
        ns: "".into(),
        name: "".into(),
        ns_id: 2,
        slot_id: 1,
        codec: CodecKind::MiniPack,
        payload: minipack::encode(&MpValue::Array(vec![MpValue::UInt(1)]), true),
    };
    let d0 = store.apply_state_slots(&[unresolved]);
    assert!(d0.is_empty());
    assert_eq!(store.rev(), 0);

    // Apply real state + glyph delta
    let d1 = store.apply_state_slots(&[
        mp_slot(
            "domain.world",
            "zone",
            &MpValue::Array(vec![
                MpValue::UInt(2339),
                MpValue::Str("Dornogal".into()),
                MpValue::Str("".into()),
                MpValue::Str("".into()),
                MpValue::UInt(0),
                MpValue::UInt(0),
                MpValue::UInt(1),
            ]),
        ),
    ]);
    assert!(d1.changed.contains(CapMask::WORLD_ZONE));
    assert_eq!(store.rev(), 1);

    // Identical state frame produces NO diff and does NOT bump rev.
    let d_dup = store.apply_state_slots(&[
        mp_slot(
            "domain.world",
            "zone",
            &MpValue::Array(vec![
                MpValue::UInt(2339),
                MpValue::Str("Dornogal".into()),
                MpValue::Str("".into()),
                MpValue::Str("".into()),
                MpValue::UInt(0),
                MpValue::UInt(0),
                MpValue::UInt(1),
            ]),
        ),
    ]);
    assert!(d_dup.is_empty());
    assert_eq!(store.rev(), 1);

    // GlyphDelta updates and removes modules incrementally.
    let mut updated = BTreeMap::new();
    updated.insert("dom_cd".into(), glyph_mod(true, &[&["gcd", "GCD", "1.0s", ""]]));
    let dg1 = store.apply_glyph_delta(true, &updated, &[]);
    assert!(dg1.changed.contains(CapMask::COMBAT_COOLDOWNS));
    assert!(store.cooldowns.as_ref().unwrap().available);

    let dg2 = store.apply_glyph_delta(true, &BTreeMap::new(), &["dom_cd".into()]);
    assert!(dg2.changed.contains(CapMask::COMBAT_COOLDOWNS));
    assert!(!store.cooldowns.as_ref().unwrap().available);

    // Epoch change resets WoW state and reports removed capabilities.
    let reset = store.on_epoch_changed();
    assert!(reset.removed.contains(CapMask::WORLD_ZONE));
    assert!(reset.removed.contains(CapMask::COMBAT_COOLDOWNS));
    assert!(store.zone.is_none());
    assert!(store.cooldowns.is_none());
    assert_eq!(store.epoch_id(), 1);

    // Verify MpValue <-> JSON roundtrip fidelity.
    let j = serde_json::json!({"a": -42, "b": [1, true, "hi", null], "c": {"k": 3.5}});
    assert_eq!(mp_to_json(&json_to_mp(&j)), j);
}

#[test]
fn r1_combat_extensions_auras_casting_cooldowns_and_vitals() {
    use wd_core::decoder::combat::decode_cast_event;

    // R1.1: target_own_debuffs (dom_tdp) isolated from shared target_debuffs (dom_td)
    let pb = glyph_mod(true, &[&["奥术充能", "4", "7.8s"], &["飞弹速射", "", "12s"]]);
    let pd = glyph_mod(true, &[]);
    let tb = glyph_mod(true, &[]);
    let td = glyph_mod(true, &[&["火焰易伤", "5", "28s"], &["点燃", "", "3.2s"]]);
    let tdp = glyph_mod(true, &[&["点燃", "", "3.2s"]]);
    let auras = decode_auras(true, Some(&pb), Some(&pd), Some(&tb), Some(&td), Some(&tdp));
    assert!(auras.available && auras.complete);
    assert_eq!(auras.target_debuffs.entries.len(), 2);
    assert_eq!(auras.target_own_debuffs.entries.len(), 1);
    assert_eq!(auras.target_own_debuffs.entries[0].name, "点燃");
    assert_eq!(auras.target_own_debuffs.entries[0].remaining_sec, Some(3.2));

    // Incomplete dom_tdp marks overall auras.complete = false
    let tdp_inc = glyph_mod(false, &[&["点燃", "", "3.2s"]]);
    let auras_inc = decode_auras(
        true,
        Some(&pb),
        Some(&pd),
        Some(&tb),
        Some(&td),
        Some(&tdp_inc),
    );
    assert!(auras_inc.available && !auras_inc.complete);
    assert!(auras_inc.target_own_debuffs.available && !auras_inc.target_own_debuffs.complete);

    // R1.2: 10-element casting state with elapsed_ms / remaining_ms / total_cast_ms + CastEvent received_at_ns
    let cast_arr = MpValue::Array(vec![
        MpValue::UInt(1),
        MpValue::UInt(30451),
        MpValue::Str("奥术冲击".into()),
        MpValue::UInt(10_000),
        MpValue::UInt(11_500),
        MpValue::UInt(0),
        MpValue::Str("".into()),
        MpValue::UInt(320),
        MpValue::UInt(1180),
        MpValue::UInt(1500),
    ]);
    let cast = decode_casting(&cast_arr).unwrap();
    assert!(cast.casting && !cast.channeling);
    assert_eq!(cast.elapsed_ms, 320);
    assert_eq!(cast.remaining_ms, 1180);
    assert_eq!(cast.total_cast_ms, 1500);
    assert_eq!(cast.duration_ms(), 1500);

    let cast_ev = decode_cast_event(
        &MpValue::Map(vec![
            (MpValue::Str("unit".into()), MpValue::Str("player".into())),
            (MpValue::Str("kind".into()), MpValue::Str("channel_stop".into())),
            (MpValue::Str("spell_id".into()), MpValue::UInt(12051)),
            (MpValue::Str("spell_name".into()), MpValue::Str("唤醒".into())),
        ]),
        11,
        0,
        9_876_543_210,
    );
    assert_eq!(cast_ev.kind, "channel_stop");
    assert_eq!(cast_ev.spell_id, 12051);
    assert_eq!(cast_ev.received_at_ns, 9_876_543_210);

    // R1.3: spell + item cooldowns (`i:<item_id>`)
    let cd_mod = glyph_mod(
        true,
        &[
            &["gcd", "GCD", "0.6s", ""],
            &["10199", "火焰冲击", "0.2s", ""],
            &["i:13937", "院长之杖", "1.5m", ""],
            &["i:13444", "特效法力药水", "45s", ""],
        ],
    );
    let cds = decode_cooldowns(true, Some(&cd_mod));
    assert!(cds.available && cds.complete);
    assert_eq!(cds.gcd_remaining_sec, Some(0.6));
    assert_eq!(cds.spells.len(), 3);
    assert_eq!(cds.spells[0].kind, "spell");
    assert_eq!(cds.spells[0].spell_id, Some(10199));
    assert_eq!(cds.spells[0].item_id, None);
    assert_eq!(cds.spells[0].remaining_sec, Some(0.2));
    assert_eq!(cds.spells[1].kind, "item");
    assert_eq!(cds.spells[1].spell_id, None);
    assert_eq!(cds.spells[1].item_id, Some(13937));
    assert_eq!(cds.spells[1].remaining_sec, Some(90.0));
    assert_eq!(cds.spells[2].kind, "item");
    assert_eq!(cds.spells[2].item_id, Some(13444));
    assert_eq!(cds.spells[2].remaining_sec, Some(45.0));

    // R1.4: 10-element vitals_meta with shapeshift_form, secondary_power, pet status, target_name
    let vmeta_arr = MpValue::Array(vec![
        MpValue::UInt(1 | 4 | 16 | 64), // combat | target_exists | target_hostile | pet_exists
        MpValue::UInt(0),               // mana
        MpValue::UInt(12_000),
        MpValue::UInt(15_000),
        MpValue::UInt(1_000_000),
        MpValue::UInt(3),               // shapeshift_form (e.g., Cat)
        MpValue::UInt(4),               // secondary_power_type (ComboPoints)
        MpValue::UInt(4),               // secondary_power
        MpValue::UInt(5),               // secondary_power_max
        MpValue::Str("训练假人".into()),
    ]);
    let vmeta = decode_vitals_meta(&vmeta_arr).unwrap();
    let dom_v = glyph_mod(true, &[&["p", "11000", "12000", "9500", "15000"]]);
    let vitals = decode_vitals(Some(&vmeta), true, Some(&dom_v));
    assert_eq!(vitals.shapeshift_form, 3);
    assert_eq!(vitals.secondary_power_type, 4);
    assert_eq!(vitals.secondary_power, Some(4));
    assert_eq!(vitals.secondary_power_max, Some(5));
    assert!(vitals.pet_exists && !vitals.pet_dead);
    assert_eq!(vitals.target_name, "训练假人");
}

#[test]
fn combat_log_and_meter_decoding_dedup_and_epoch_reset() {
    use wd_core::decoder::combat::{
        decode_log_filter, decode_meter_reset_event, decode_meter_state, decode_meter_updated_event,
    };

    let mut store = DomainStore::new();

    // 1. Apply log_filter Plan A positional array
    let lf_arr = MpValue::Array(vec![
        MpValue::UInt(1 | 2 | 4), // enabled | restricted | unit_icons
        MpValue::UInt(1),         // filter_index
        MpValue::Str("我的动作".into()),
        MpValue::UInt(0x0511),    // source_flags
        MpValue::UInt(0),         // dest_flags
        MpValue::UInt(18),        // enabled_events_count
        MpValue::UInt(0),         // dropped_in_addon
    ]);
    let lf_meta = decode_log_filter(&lf_arr).unwrap();
    assert!(lf_meta.enabled && lf_meta.restricted && lf_meta.unit_icons);
    assert_eq!(lf_meta.filter_name, "我的动作");
    assert_eq!(lf_meta.enabled_events_count, 18);

    let d_state = store.apply_state_slots(&[
        mp_slot("domain.combat", "log_filter", &lf_arr),
        mp_slot(
            "domain.combat",
            "meter",
            &MpValue::Array(vec![
                MpValue::UInt(1 | 2 | 4), // available | in_combat | cvar_enabled
                MpValue::UInt(7),         // current_session_id
                MpValue::UInt(6),         // last_completed_session_id
                MpValue::UInt(7),         // session_count
                MpValue::Str("衰老的黑暗犬".into()),
            ]),
        ),
    ]);
    assert!(d_state.changed.contains(CapMask::COMBAT_LOG));
    assert!(d_state.changed.contains(CapMask::COMBAT_METER));
    let meter = store.meter.as_ref().expect("meter state");
    assert!(meter.available && meter.in_combat && meter.cvar_enabled);
    assert_eq!(meter.current_session_id, 7);
    assert_eq!(meter.last_completed_session_id, 6);
    assert_eq!(meter.session_count, 7);
    assert_eq!(meter.current_session_name, "衰老的黑暗犬");

    // 2. Apply dom_clog glyph rows out-of-order (circular wrap) and duplicate identical lines
    let mut mods = BTreeMap::new();
    mods.insert(
        "dom_clog".to_string(),
        glyph_mod(
            true,
            &[
                &["3", "你的 点燃 命中 不稳定的法力裂隙 68 火焰."],
                &["1", "你的 炎爆术 命中 不稳定的法力裂隙 945 火焰."],
                &["2", "你的 点燃 命中 不稳定的法力裂隙 68 火焰."],
            ],
        ),
    );
    let d_glyph = store.apply_glyph_snapshot(true, &mods);
    assert!(d_glyph.changed.contains(CapMask::COMBAT_LOG));
    let evs = store.drain_combat_log_events();
    assert_eq!(evs.len(), 3);
    assert_eq!(evs[0].seq, 1);
    assert_eq!(evs[0].lost, 0);
    assert_eq!(evs[1].seq, 2);
    assert_eq!(evs[1].lost, 0);
    assert_eq!(evs[2].seq, 3);
    assert_eq!(evs[2].lost, 0);
    assert_eq!(evs[1].text, evs[2].text);

    // 3. Re-sending the same glyph frame emits 0 duplicates; gap 3 -> 6 reports lost = 2
    let _ = store.apply_glyph_delta(true, &mods, &[]);
    assert!(store.drain_combat_log_events().is_empty());

    let mut delta_mods = BTreeMap::new();
    delta_mods.insert(
        "dom_clog".to_string(),
        glyph_mod(
            true,
            &[
                &["3", "你的 点燃 命中 不稳定的法力裂隙 68 火焰."],
                &["6", "你的 火焰冲击 命中 衰老的黑暗犬 47 火焰."],
            ],
        ),
    );
    let _ = store.apply_glyph_delta(true, &delta_mods, &[]);
    let evs2 = store.drain_combat_log_events();
    assert_eq!(evs2.len(), 1);
    assert_eq!(evs2[0].seq, 6);
    assert_eq!(evs2[0].lost, 2);
    assert_eq!(store.log.as_ref().unwrap().last_seq, 6);
    assert!(store.log.as_ref().unwrap().available && store.log.as_ref().unwrap().complete);

    // 4. Epoch reset clears state & resets last_seq so seq=1 after /reload is accepted
    let d_epoch = store.on_epoch_changed();
    assert!(d_epoch.removed.contains(CapMask::COMBAT_LOG));
    assert!(d_epoch.removed.contains(CapMask::COMBAT_METER));
    let mut after_reload = BTreeMap::new();
    after_reload.insert(
        "dom_clog".to_string(),
        glyph_mod(true, &[&["1", "新纪元第一条"]]),
    );
    let _ = store.apply_glyph_snapshot(true, &after_reload);
    let evs3 = store.drain_combat_log_events();
    assert_eq!(evs3.len(), 1);
    assert_eq!(evs3[0].seq, 1);
    assert_eq!(evs3[0].lost, 0);

    // 5. Legacy map decoders for meter state & events
    let m_legacy = decode_meter_state(&MpValue::Map(vec![
        (MpValue::Str("available".into()), MpValue::Bool(true)),
        (MpValue::Str("current_session_id".into()), MpValue::UInt(12)),
    ]))
    .unwrap();
    assert!(m_legacy.available && m_legacy.current_session_id == 12);

    let upd = decode_meter_updated_event(
        &MpValue::Map(vec![
            (MpValue::Str("current_session_id".into()), MpValue::UInt(12)),
            (MpValue::Str("last_completed_session_id".into()), MpValue::UInt(12)),
            (MpValue::Str("session_count".into()), MpValue::UInt(4)),
            (MpValue::Str("in_combat".into()), MpValue::Bool(false)),
            (MpValue::Str("reason".into()), MpValue::Str("combat_end".into())),
        ]),
        9,
        0,
    );
    assert_eq!(upd.current_session_id, 12);
    assert_eq!(upd.reason, "combat_end");
    let rst = decode_meter_reset_event(&MpValue::Map(vec![]), 10, 0);
    assert!(rst.reset);

    // 6. Selectors and read_state_value
    assert_eq!(CapMask::from_selector("combat.log"), Some(CapMask::COMBAT_LOG));
    assert_eq!(CapMask::from_selector("combat.meter"), Some(CapMask::COMBAT_METER));
    assert!(store.read_state_value("combat", "log").is_ok());
    assert!(store.read_state_value("combat", "meter").is_ok());
}

#[test]
fn raid_boss_social_group_and_enhanced_combat_log_events() {
    use wd_core::decoder::combat::{
        decode_boss_alert_event, decode_boss_engage_event, decode_countdown_event,
        decode_encounter_event, decode_log_filter,
    };
    use wd_core::decoder::social::{
        decode_group_changed_event, decode_raid_target_changed_event, decode_ready_check_event,
    };

    let mut store = DomainStore::new();

    // 1. Enhanced combat.log: braces flags + queue/lag telemetry + 3-column [seq, wow_ms, text]
    let lf_arr = MpValue::Array(vec![
        MpValue::UInt(1 | 2 | 64 | 128 | 256), // enabled | restricted | unit/spell/item braces
        MpValue::UInt(3),
        MpValue::Str("Raid".into()),
        MpValue::UInt(0x8048),
        MpValue::UInt(0x0511),
        MpValue::UInt(11),
        MpValue::UInt(0),
        MpValue::UInt(32),  // queue_depth -> triggers "elevated"
        MpValue::UInt(64),  // queue_peak
        MpValue::UInt(260), // queue_lag_ms
    ]);
    let lf_meta = decode_log_filter(&lf_arr).unwrap();
    assert!(lf_meta.unit_braces && lf_meta.spell_braces && lf_meta.item_braces);
    assert!(!lf_meta.timestamp && !lf_meta.full_text);
    assert_eq!(lf_meta.queue_depth, 32);
    assert_eq!(lf_meta.queue_peak, 64);
    assert_eq!(lf_meta.queue_lag_ms, 260);

    // 2. Boss meta + dom_boss + dom_bcast + boss1 AuraContainer
    let boss_meta = MpValue::Array(vec![
        MpValue::UInt(0b00011), // boss1 & boss2 exist
        MpValue::UInt(0b00010), // boss2 dead
        MpValue::UInt(0b01),    // boss1 casting (kind=1)
        MpValue::UInt(0b00001), // boss1 notInterruptible known
        MpValue::UInt(0b00001), // boss1 notInterruptible = true
        MpValue::Array(vec![
            MpValue::UInt(3),
            MpValue::UInt(0),
            MpValue::UInt(0),
            MpValue::UInt(0),
            MpValue::UInt(0),
        ]),
        MpValue::Array(vec![
            MpValue::UInt(42),
            MpValue::NegInt(1),
            MpValue::NegInt(1),
            MpValue::NegInt(1),
            MpValue::NegInt(1),
        ]),
        MpValue::Array(vec![
            MpValue::UInt(100),
            MpValue::NegInt(1),
            MpValue::NegInt(1),
            MpValue::NegInt(1),
            MpValue::NegInt(1),
        ]),
        MpValue::UInt(452_180),
    ]);

    // 3. Social group FAST state + DATA roster stream
    let group_state = MpValue::Array(vec![
        MpValue::UInt(1 | 2 | 8), // in_group | in_raid | is_assistant
        MpValue::UInt(2),
        MpValue::UInt(14),
        MpValue::UInt(440_120),
    ]);
    let d1 = store.apply_state_slots(&[
        mp_slot("domain.combat", "log_filter", &lf_arr),
        mp_slot("domain.combat", "boss_meta", &boss_meta),
        mp_slot("domain.social", "group", &group_state),
    ]);
    assert!(d1.changed.contains(CapMask::COMBAT_BOSS));
    assert!(d1.changed.contains(CapMask::SOCIAL_GROUP));
    assert!(!store.group.as_ref().unwrap().roster_synced);

    let roster_mp = MpValue::Map(vec![
        (MpValue::Str("r".into()), MpValue::UInt(14)),
        (MpValue::Str("f".into()), MpValue::UInt(1 | 2 | 8)),
        (MpValue::Str("s".into()), MpValue::UInt(2)),
        (MpValue::Str("t".into()), MpValue::UInt(440_120)),
        (
            MpValue::Str("m".into()),
            MpValue::Array(vec![
                MpValue::Array(vec![
                    MpValue::Str("raid1".into()),
                    MpValue::Str("Kootain Sundowner".into()),
                    MpValue::Str("Kootain Sundowner".into()),
                    MpValue::UInt(1),
                    MpValue::Str("WARRIOR".into()),
                    MpValue::UInt(1), // TANK
                    MpValue::UInt(1), // MAINTANK
                    MpValue::UInt(2), // leader
                    MpValue::UInt(1), // online
                    MpValue::UInt(6), // square
                    MpValue::Str("Player-1-AAAA".into()),
                ]),
                MpValue::Array(vec![
                    MpValue::Str("raid2".into()),
                    MpValue::Str("温文爾雅 内斯塔".into()),
                    MpValue::Str("温文爾雅 内斯塔".into()),
                    MpValue::UInt(2),
                    MpValue::Str("SHAMAN".into()),
                    MpValue::UInt(2), // HEALER
                    MpValue::UInt(0),
                    MpValue::UInt(1),
                    MpValue::UInt(1 | 2), // online | dead
                    MpValue::UInt(0),
                    MpValue::Str("Player-1-BBBB".into()),
                ]),
            ]),
        ),
    ]);
    let roster_bytes = wb_proto::minipack::encode(&roster_mp, true);
    let d_stream = store.apply_stream(
        "domain.social",
        "roster",
        wb_types::proto::CodecKind::MiniPack,
        &roster_bytes,
    );
    assert!(d_stream.changed.contains(CapMask::SOCIAL_GROUP));
    let grp = store.group.as_ref().unwrap();
    assert!(grp.in_group && grp.in_raid && grp.is_assistant && grp.roster_synced);
    assert_eq!(grp.members.len(), 2);
    assert_eq!(grp.members[0].name, "Kootain Sundowner");
    assert_eq!(grp.members[0].role, "TANK");
    assert_eq!(grp.members[0].raid_role, "MAINTANK");
    assert_eq!(grp.members[0].raid_target_icon, 6);
    assert!(grp.members[1].dead);

    // 4. Glyph snapshot for dom_clog (3-column), dom_boss, dom_bcast, dom_b1b/d
    let mut mods = BTreeMap::new();
    mods.insert(
        "dom_clog".into(),
        glyph_mod(
            true,
            &[&[
                "10",
                "452310",
                "[拉格纳罗斯] [拉格纳罗斯之怒] 影响 [Kootain Sundowner] 3.",
            ]],
        ),
    );
    mods.insert(
        "dom_boss".into(),
        glyph_mod(
            true,
            &[
                &["b1", "拉格纳罗斯", "Kootain Sundowner", "712000", "1000000", "85", "100"],
                &["b2", "烈焰之子", "", "0", "50000", "0", "0"],
            ],
        ),
    );
    mods.insert(
        "dom_bcast".into(),
        glyph_mod(true, &[&["b1", "拉格纳罗斯之怒", "1.6s"]]),
    );
    mods.insert("dom_b1b".into(), glyph_mod(true, &[&["熔火护盾", "3", "14s"]]));
    mods.insert("dom_b1d".into(), glyph_mod(true, &[&["破甲攻击", "5", "24s"]]));

    let d_glyph = store.apply_glyph_snapshot(true, &mods);
    assert!(d_glyph.changed.contains(CapMask::COMBAT_BOSS));
    assert!(d_glyph.changed.contains(CapMask::COMBAT_LOG));

    let log_evs = store.drain_combat_log_events();
    assert_eq!(log_evs.len(), 1);
    assert_eq!(log_evs[0].seq, 10);
    assert_eq!(log_evs[0].wow_ms, 452_310);

    let bosses = store.boss.as_ref().expect("bosses state");
    assert!(bosses.available && bosses.complete);
    assert_eq!(bosses.wow_ms, 452_180);
    assert_eq!(bosses.bosses.len(), 2);
    let b1 = &bosses.bosses[0];
    assert_eq!(b1.unit, "boss1");
    assert_eq!(b1.name, "拉格纳罗斯");
    assert_eq!(b1.target_name, "Kootain Sundowner");
    assert_eq!(b1.hp, Some(712_000));
    assert_eq!(b1.power, Some(85));
    assert_eq!(b1.alt_power, Some(42));
    assert_eq!(b1.alt_power_max, Some(100));
    let cast = b1.casting.as_ref().expect("boss1 casting");
    assert_eq!(cast.kind, "cast");
    assert_eq!(cast.spell_name, "拉格纳罗斯之怒");
    assert_eq!(cast.remaining_sec, Some(1.6));
    assert_eq!(cast.not_interruptible, Some(true));
    assert_eq!(b1.buffs.entries.len(), 1);
    assert_eq!(b1.buffs.entries[0].name, "熔火护盾");
    assert_eq!(b1.debuffs.entries[0].stacks, Some(5));
    assert!(bosses.bosses[1].dead);

    // 5. New combat.events and social.group event decoders
    let enc = decode_encounter_event(
        &MpValue::Map(vec![
            (MpValue::Str("phase".into()), MpValue::Str("start".into())),
            (MpValue::Str("encounter_id".into()), MpValue::UInt(672)),
            (MpValue::Str("name".into()), MpValue::Str("拉格纳罗斯".into())),
            (MpValue::Str("difficulty_id".into()), MpValue::UInt(9)),
            (MpValue::Str("group_size".into()), MpValue::UInt(40)),
            (MpValue::Str("wow_ms".into()), MpValue::UInt(450_100)),
        ]),
        1,
        0,
    );
    assert_eq!(enc.group_size, 40);
    assert_eq!(enc.wow_ms, 450_100);

    let alert = decode_boss_alert_event(
        &MpValue::Map(vec![
            (MpValue::Str("kind".into()), MpValue::Str("monster_yell".into())),
            (MpValue::Str("sender".into()), MpValue::Str("拉格纳罗斯".into())),
            (MpValue::Str("text".into()), MpValue::Str("太早了！".into())),
            (MpValue::Str("wow_ms".into()), MpValue::UInt(450_120)),
        ]),
        2,
        0,
    );
    assert_eq!(alert.kind, "monster_yell");
    assert_eq!(alert.wow_ms, 450_120);

    let cd = decode_countdown_event(
        &MpValue::Map(vec![
            (MpValue::Str("timer_type".into()), MpValue::UInt(3)),
            (MpValue::Str("duration_sec".into()), MpValue::UInt(10)),
            (MpValue::Str("total_sec".into()), MpValue::UInt(10)),
            (MpValue::Str("wow_ms".into()), MpValue::UInt(440_100)),
        ]),
        3,
        0,
    );
    assert_eq!(cd.duration_sec, 10);

    let eng = decode_boss_engage_event(
        &MpValue::Map(vec![
            (
                MpValue::Str("active_units".into()),
                MpValue::Array(vec![MpValue::Str("boss1".into()), MpValue::Str("boss2".into())]),
            ),
            (MpValue::Str("wow_ms".into()), MpValue::UInt(450_150)),
        ]),
        4,
        0,
    );
    assert_eq!(eng.active_units, vec!["boss1", "boss2"]);

    let gc = decode_group_changed_event(
        &MpValue::Map(vec![
            (MpValue::Str("in_group".into()), MpValue::Bool(true)),
            (MpValue::Str("in_raid".into()), MpValue::Bool(true)),
            (MpValue::Str("size".into()), MpValue::UInt(25)),
            (MpValue::Str("roster_rev".into()), MpValue::UInt(15)),
            (MpValue::Str("reason".into()), MpValue::Str("group_roster_update".into())),
            (MpValue::Str("wow_ms".into()), MpValue::UInt(445_000)),
        ]),
        5,
        0,
    );
    assert_eq!(gc.size, 25);

    let rt = decode_raid_target_changed_event(
        &MpValue::Map(vec![
            (
                MpValue::Str("targets".into()),
                MpValue::Map(vec![(MpValue::Str("raid1".into()), MpValue::UInt(8))]),
            ),
            (MpValue::Str("wow_ms".into()), MpValue::UInt(445_500)),
        ]),
        6,
        0,
    );
    assert_eq!(rt.targets.get("raid1"), Some(&8));

    let rc = decode_ready_check_event(
        &MpValue::Map(vec![
            (MpValue::Str("phase".into()), MpValue::Str("confirm".into())),
            (MpValue::Str("unit".into()), MpValue::Str("raid2".into())),
            (MpValue::Str("name".into()), MpValue::Str("温文爾雅 内斯塔".into())),
            (MpValue::Str("ready".into()), MpValue::Bool(true)),
            (MpValue::Str("wow_ms".into()), MpValue::UInt(446_000)),
        ]),
        7,
        0,
    );
    assert_eq!(rc.ready, Some(true));

    // 6. Secret-piercing `dom_rt` & `dom_rtm` Glyph raid target icons (party/raid/target/focus/nameplates) + `dom_boss` 8th col icon
    let mut rt_mods = BTreeMap::new();
    rt_mods.insert(
        "dom_rt".to_string(),
        glyph_mod(
            true,
            &[
                &["r1", "6", "", "", "", "", "", ""],
                &["tf", "7", "5", "", "", "", "", ""],
            ],
        ),
    );
    rt_mods.insert(
        "dom_rtm".to_string(),
        glyph_mod(
            true,
            &[
                &["8", "nameplate3", "瑞文戴尔男爵", "1", "120000", "200000"],
                &["7", "target", "图萨丁暗影法师", "1", "8000", "10000"],
                &["7", "nameplate5", "图萨丁暗影法师", "1", "8000", "10000"], // dup icon 7 -> target wins over nameplate5
                &["5", "focus", "哀嚎的女妖", "1", "5000", "5000"],
            ],
        ),
    );
    rt_mods.insert(
        "dom_boss".to_string(),
        glyph_mod(
            true,
            &[&[
                "b1",
                "拉格纳罗斯",
                "Kootain Sundowner",
                "700000",
                "1000000",
                "80",
                "100",
                "8",
            ]],
        ),
    );
    let d_rt = store.apply_glyph_delta(true, &rt_mods, &[]);
    assert!(d_rt.changed.contains(CapMask::SOCIAL_GROUP));
    assert!(d_rt.changed.contains(CapMask::COMBAT_BOSS));
    let grp_after = store.group.as_ref().unwrap();
    assert_eq!(grp_after.members[0].raid_target_icon, 6);
    assert_eq!(grp_after.raid_targets.get("raid1"), Some(&6));
    assert_eq!(grp_after.raid_targets.get("nameplate3"), Some(&8));
    assert_eq!(grp_after.raid_targets.get("target"), Some(&7));
    assert_eq!(grp_after.raid_targets.get("focus"), Some(&5));
    // marked_units deduplicated by icon (8 -> 7 -> 6 -> 5)
    assert_eq!(grp_after.marked_units.len(), 4);
    assert_eq!(grp_after.marked_units[0].icon, 8);
    assert_eq!(grp_after.marked_units[0].name, "瑞文戴尔男爵");
    assert_eq!(grp_after.marked_units[0].unit, "nameplate3");
    assert!(grp_after.marked_units[0].hostile);
    assert_eq!(grp_after.marked_units[0].hp, Some(120_000));
    assert_eq!(grp_after.marked_units[1].icon, 7);
    assert_eq!(grp_after.marked_units[1].unit, "target");
    assert_eq!(grp_after.marked_units[2].icon, 6);
    assert_eq!(grp_after.marked_units[2].unit, "raid1");
    assert_eq!(grp_after.marked_units[3].icon, 5);
    assert_eq!(grp_after.marked_units[3].name, "哀嚎的女妖");
    let rt_events = store.drain_raid_target_events();
    assert_eq!(rt_events.len(), 1);
    assert_eq!(rt_events[0].targets.get("nameplate3"), Some(&8));
    // Re-applying identical dom_rt/dom_rtm emits 0 duplicate events; identical Lua map also deduplicates
    let _ = store.apply_glyph_delta(true, &rt_mods, &[]);
    assert!(store.drain_raid_target_events().is_empty());
    assert!(!store.note_lua_raid_targets(&rt_events[0].targets));
    // Boss 8th column icon
    assert_eq!(store.boss.as_ref().unwrap().bosses[0].raid_target_icon, 8);

    // 7. Selectors, snapshot serialization, and epoch reset
    assert_eq!(CapMask::from_selector("combat.boss"), Some(CapMask::COMBAT_BOSS));
    assert_eq!(CapMask::from_selector("social"), Some(CapMask::SOCIAL_ALL));
    assert_eq!(CapMask::from_selector("social.group"), Some(CapMask::SOCIAL_GROUP));
    let snap = store.build_snapshot(CapMask::ALL);
    assert!(snap.combat.as_ref().unwrap().boss.is_some());
    assert!(snap.social.as_ref().unwrap().group.is_some());
    let log_st = store.log.as_ref().unwrap();
    assert_eq!(log_st.queue_depth, 32);
    assert_eq!(log_st.queue_peak, 64);
    assert_eq!(log_st.queue_lag_ms, 260);
    assert!(log_st.lines_per_sec >= 1);
    assert_eq!(log_st.congestion, "elevated");

    // Push congested filter telemetry (queue_depth=250, queue_lag_ms=900)
    let lf_congested = MpValue::Array(vec![
        MpValue::UInt(1 | 2 | 64 | 128 | 256),
        MpValue::UInt(3),
        MpValue::Str("Raid".into()),
        MpValue::UInt(0x8048),
        MpValue::UInt(0x0511),
        MpValue::UInt(11),
        MpValue::UInt(1),
        MpValue::UInt(250),
        MpValue::UInt(250),
        MpValue::UInt(900),
    ]);
    let d_cong = store.apply_state_slots(&[mp_slot("domain.combat", "log_filter", &lf_congested)]);
    assert!(d_cong.changed.contains(CapMask::COMBAT_LOG));
    assert_eq!(store.log.as_ref().unwrap().congestion, "congested");

    let d_epoch = store.on_epoch_changed();
    assert!(d_epoch.removed.contains(CapMask::COMBAT_BOSS));
    assert!(d_epoch.removed.contains(CapMask::SOCIAL_GROUP));
}
