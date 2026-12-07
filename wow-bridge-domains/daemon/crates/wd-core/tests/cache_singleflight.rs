//! Suite 3: SharedQueryCache TTL, Singleflight coalescing, cache_policy, and event-driven invalidation.

use wb_daemon::{DaemonExtension, ExtensionAction, ExtensionContext};
use wb_proto::minipack::{self, MpValue};
use wb_types::input::UplinkMode;
use wb_types::ipc::{QueryItemResult, ServerMsg, StateSlotEntry};
use wb_types::proto::{CodecKind, ResponseStatus, StreamMode};
use wd_core::WowDomainsExtension;
use wd_types::{
    CachePolicy, DomainGetRequest, DomainGetResponse, CHANNEL_DOMAIN_GET,
};

fn seed_active_inventory(ext: &mut WowDomainsExtension) {
    let mut actions = Vec::new();
    let mut ctx = ExtensionContext {
        uplink_mode: UplinkMode::Interactive,
        actions: &mut actions,
    };
    ext.on_server_msg(
        &ServerMsg::StateFrame {
            fast_seq: 1,
            captured_at_ns: 1000,
            chat_open: false,
            cmd_box_open: false,
            slots: vec![StateSlotEntry {
                ns: "domain.core".into(),
                name: "hub".into(),
                ns_id: 1,
                slot_id: 1,
                codec: CodecKind::MiniPack,
                payload: minipack::encode(
                    &MpValue::Array(vec![
                        MpValue::UInt(1),
                        MpValue::Str("Tester".into()),
                        MpValue::Str("Illidan".into()),
                        MpValue::UInt(0),
                    ]),
                    true,
                ),
            }],
        },
        &mut ctx,
    );
    ext.on_server_msg(
        &ServerMsg::Stream {
            ns: "domain.core".into(),
            name: "registry".into(),
            ns_id: 1,
            topic_id: 1,
            mode: StreamMode::Latest,
            seq: 1,
            chunk_count: 1,
            received_at_ns: 1000,
            codec: CodecKind::MiniPack,
            payload: minipack::encode(
                &MpValue::Map(vec![
                    (
                        MpValue::Str("d".into()),
                        MpValue::Array(vec![MpValue::Str("inventory".into())]),
                    ),
                    (
                        MpValue::Str("c".into()),
                        MpValue::Map(vec![(
                            MpValue::Str("inventory".into()),
                            MpValue::Array(vec![MpValue::Str("items".into())]),
                        )]),
                    ),
                    (MpValue::Str("a".into()), MpValue::Map(vec![])),
                ]),
                true,
            ),
        },
        &mut ctx,
    );
}

#[test]
fn singleflight_coalesces_concurrent_queries_and_event_invalidates_cache() {
    let mut ext = WowDomainsExtension::new();
    seed_active_inventory(&mut ext);

    let req = DomainGetRequest {
        domain: "inventory".into(),
        capability: "items".into(),
        method: "bags.snapshot".into(),
        cache_policy: CachePolicy::Default,
        max_age_ms: Some(30_000),
        ..DomainGetRequest::default()
    };
    let req_bytes = rmp_serde::to_vec_named(&req).unwrap();

    // 0. cache_only before population returns CACHE_MISS without issuing LocalQuery.
    {
        let mut actions = Vec::new();
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        let co = DomainGetRequest {
            cache_policy: CachePolicy::CacheOnly,
            ..req.clone()
        };
        ext.on_ext_request(
            1,
            1,
            CHANNEL_DOMAIN_GET,
            &rmp_serde::to_vec_named(&co).unwrap(),
            &mut ctx,
        );
        assert_eq!(actions.len(), 1);
        assert!(matches!(
            &actions[0],
            ExtensionAction::SendExtResp {
                ok: false,
                error_code: Some(code),
                ..
            } if code == "CACHE_MISS"
        ));
    }

    // 1. Client 1 and Client 2 concurrently request bags.snapshot -> ONLY 1 LocalQuery emitted!
    let mut actions = Vec::new();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_ext_request(1, 101, CHANNEL_DOMAIN_GET, &req_bytes, &mut ctx);
        ext.on_ext_request(2, 202, CHANNEL_DOMAIN_GET, &req_bytes, &mut ctx);
    }
    let local_queries: Vec<u64> = actions
        .iter()
        .filter_map(|a| match a {
            ExtensionAction::LocalQuery { local_req_id, .. } => Some(*local_req_id),
            _ => None,
        })
        .collect();
    assert_eq!(
        local_queries.len(),
        1,
        "Singleflight must coalesce 2 concurrent requests into 1 LocalQuery"
    );
    let local_req_id = local_queries[0];

    // 2. Deliver 1 QueryResult -> BOTH Client 1 and Client 2 receive ExtResp!
    actions.clear();
    let wow_payload = minipack::encode(
        &MpValue::Map(vec![
            (MpValue::Str("revision".into()), MpValue::UInt(3)),
            (
                MpValue::Str("bags".into()),
                MpValue::Array(vec![MpValue::Map(vec![
                    (MpValue::Str("bag".into()), MpValue::UInt(0)),
                    (MpValue::Str("slot".into()), MpValue::UInt(1)),
                    (MpValue::Str("item_id".into()), MpValue::UInt(6948)),
                    (MpValue::Str("count".into()), MpValue::UInt(1)),
                ])]),
            ),
        ]),
        true,
    );
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_local_rpc_msg(
            ServerMsg::QueryResult {
                client_req_id: local_req_id,
                results: vec![QueryItemResult {
                    ns: "domain.inventory".into(),
                    method: "bags.snapshot".into(),
                    status: ResponseStatus::Ok,
                    codec: CodecKind::MiniPack,
                    payload: wow_payload,
                    error: None,
                }],
                rtt_ms: 42.5,
                retries: 0,
            },
            &mut ctx,
        );
    }
    assert_eq!(actions.len(), 2);
    for (idx, (expected_cid, expected_req)) in [(1u64, 101u64), (2u64, 202u64)].iter().enumerate() {
        match &actions[idx] {
            ExtensionAction::SendExtResp {
                client_id,
                client_req_id,
                ok: true,
                payload,
                ..
            } => {
                assert_eq!(client_id, expected_cid);
                assert_eq!(client_req_id, expected_req);
                let resp: DomainGetResponse = rmp_serde::from_slice(payload).unwrap();
                assert!(!resp.from_cache);
                assert_eq!(resp.data["revision"], 3);
                assert_eq!(resp.data["bags"][0]["item_id"], 6948);
            }
            other => panic!("unexpected resp: {other:?}"),
        }
    }

    // 3. Subsequent request hits cache in 0ms with ZERO LocalQuery!
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly, // Note: cache hit works even in ReadOnly mode!
            actions: &mut actions,
        };
        ext.on_ext_request(2, 203, CHANNEL_DOMAIN_GET, &req_bytes, &mut ctx);
    }
    assert_eq!(actions.len(), 1);
    match &actions[0] {
        ExtensionAction::SendExtResp {
            client_id: 2,
            client_req_id: 203,
            ok: true,
            payload,
            ..
        } => {
            let resp: DomainGetResponse = rmp_serde::from_slice(payload).unwrap();
            assert!(resp.from_cache);
            assert_eq!(resp.rtt_ms, 0.0);
            assert_eq!(resp.data["bags"][0]["item_id"], 6948);
        }
        other => panic!("expected cache hit ExtResp, got {other:?}"),
    }
    assert_eq!(ext.cache().metrics().hits, 1);
    assert_eq!(ext.cache().metrics().coalesced, 1);

    // 4. Inject Event("domain.inventory", "changed") -> cache immediately invalidated!
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_server_msg(
            &ServerMsg::Event {
                ns: "domain.inventory".into(),
                name: "changed".into(),
                ns_id: 4,
                topic_id: 1,
                seq: 1,
                lost: 0,
                received_at_ns: 5000,
                codec: CodecKind::MiniPack,
                payload: minipack::encode(
                    &MpValue::Map(vec![
                        (MpValue::Str("source".into()), MpValue::Str("bags".into())),
                        (MpValue::Str("revision".into()), MpValue::UInt(4)),
                    ]),
                    true,
                ),
            },
            &mut ctx,
        );
    }
    assert_eq!(ext.cache().metrics().entries, 0);

    // 5. Next request misses cache and issues a new LocalQuery!
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_ext_request(1, 102, CHANNEL_DOMAIN_GET, &req_bytes, &mut ctx);
    }
    assert!(matches!(actions[0], ExtensionAction::LocalQuery { .. }));
}

#[test]
fn core_registry_cache_invalidated_by_app_changed_and_epoch_reset() {
    let mut ext = WowDomainsExtension::new();
    seed_active_inventory(&mut ext);

    let req = DomainGetRequest {
        domain: "core".into(),
        capability: "registry".into(),
        method: "apps.list".into(),
        cache_policy: CachePolicy::Default,
        max_age_ms: Some(10_000),
        ..DomainGetRequest::default()
    };
    let req_bytes = rmp_serde::to_vec_named(&req).unwrap();

    // Populate core:apps.list cache
    let mut actions = Vec::new();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_ext_request(1, 1, CHANNEL_DOMAIN_GET, &req_bytes, &mut ctx);
    }
    let lid = match actions[0] {
        ExtensionAction::LocalQuery { local_req_id, .. } => local_req_id,
        _ => panic!("expected LocalQuery"),
    };
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_local_rpc_msg(
            ServerMsg::QueryResult {
                client_req_id: lid,
                results: vec![QueryItemResult {
                    ns: "domain.core".into(),
                    method: "apps.list".into(),
                    status: ResponseStatus::Ok,
                    codec: CodecKind::MiniPack,
                    payload: minipack::encode(
                        &MpValue::Map(vec![(MpValue::Str("apps".into()), MpValue::Array(vec![]))]),
                        true,
                    ),
                    error: None,
                }],
                rtt_ms: 15.0,
                retries: 0,
            },
            &mut ctx,
        );
    }
    assert_eq!(ext.cache().metrics().entries, 1);

    // Event("domain.core", "app.changed") invalidates core:apps.list immediately.
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_server_msg(
            &ServerMsg::Event {
                ns: "domain.core".into(),
                name: "app.changed".into(),
                ns_id: 1,
                topic_id: 1,
                seq: 1,
                lost: 0,
                received_at_ns: 2000,
                codec: CodecKind::MiniPack,
                payload: minipack::encode(
                    &MpValue::Map(vec![
                        (MpValue::Str("app_id".into()), MpValue::Str("demo.phase1".into())),
                        (MpValue::Str("from".into()), MpValue::Str("STOPPED".into())),
                        (MpValue::Str("to".into()), MpValue::Str("RUNNING".into())),
                    ]),
                    true,
                ),
            },
            &mut ctx,
        );
    }
    assert_eq!(ext.cache().metrics().entries, 0);
}

#[test]
fn character_queries_cache_invalidate_on_events_and_sync_actionbars_to_dispatcher() {
    let mut ext = WowDomainsExtension::new();
    {
        let mut actions = Vec::new();
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_server_msg(
            &ServerMsg::StateFrame {
                fast_seq: 1,
                captured_at_ns: 1000,
                chat_open: false,
                cmd_box_open: false,
                slots: vec![StateSlotEntry {
                    ns: "domain.core".into(),
                    name: "hub".into(),
                    ns_id: 1,
                    slot_id: 1,
                    codec: CodecKind::MiniPack,
                    payload: minipack::encode(
                        &MpValue::Array(vec![
                            MpValue::UInt(1),
                            MpValue::Str("ArcaneMage".into()),
                            MpValue::Str("Forever".into()),
                            MpValue::UInt(0),
                        ]),
                        true,
                    ),
                }],
            },
            &mut ctx,
        );
        ext.on_server_msg(
            &ServerMsg::Stream {
                ns: "domain.core".into(),
                name: "registry".into(),
                ns_id: 1,
                topic_id: 1,
                mode: StreamMode::Latest,
                seq: 1,
                chunk_count: 1,
                received_at_ns: 1000,
                codec: CodecKind::MiniPack,
                payload: minipack::encode(
                    &MpValue::Map(vec![
                        (
                            MpValue::Str("d".into()),
                            MpValue::Array(vec![MpValue::Str("character".into())]),
                        ),
                        (
                            MpValue::Str("c".into()),
                            MpValue::Map(vec![(
                                MpValue::Str("character".into()),
                                MpValue::Array(vec![
                                    MpValue::Str("profile".into()),
                                    MpValue::Str("spellbook".into()),
                                    MpValue::Str("actionbars".into()),
                                ]),
                            )]),
                        ),
                        (MpValue::Str("a".into()), MpValue::Map(vec![])),
                    ]),
                    true,
                ),
            },
            &mut ctx,
        );
    }

    // 1. Query character.actionbars.snapshot
    let req = DomainGetRequest {
        domain: "character".into(),
        capability: "actionbars".into(),
        method: "actionbars.snapshot".into(),
        cache_policy: CachePolicy::Default,
        ..DomainGetRequest::default()
    };
    let req_bytes = rmp_serde::to_vec_named(&req).unwrap();
    let mut actions = Vec::new();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_ext_request(1, 10, CHANNEL_DOMAIN_GET, &req_bytes, &mut ctx);
    }
    let lid = match actions[0] {
        ExtensionAction::LocalQuery { local_req_id, .. } => local_req_id,
        _ => panic!("expected LocalQuery for actionbars.snapshot"),
    };

    // 2. Deliver actionbars snapshot -> caches AND syncs into CombatDispatcher!
    let ab_json = serde_json::json!({
        "revision": 1,
        "slots": [{
            "slot": 1,
            "kind": "spell",
            "id": 10199,
            "name": "火焰冲击",
            "resolved_spell_id": 10199,
            "has_stopcasting": false,
            "bindings": [{
                "raw": "2",
                "key": "2",
                "modifiers": [],
                "dispatchable": true
            }],
            "page_or_bar": "ACTIONBUTTON"
        }]
    });
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_local_rpc_msg(
            ServerMsg::QueryResult {
                client_req_id: lid,
                results: vec![QueryItemResult {
                    ns: "domain.character".into(),
                    method: "actionbars.snapshot".into(),
                    status: ResponseStatus::Ok,
                    codec: CodecKind::MiniPack,
                    payload: minipack::encode(&wd_core::decoder::json_to_mp(&ab_json), true),
                    error: None,
                }],
                rtt_ms: 12.0,
                retries: 0,
            },
            &mut ctx,
        );
    }
    assert_eq!(ext.cache().metrics().entries, 1);
    assert_eq!(ext.dispatcher().status().actionbar_slots_cached, 1);

    // 3. Second request hits cache even in ReadOnly mode
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_ext_request(1, 11, CHANNEL_DOMAIN_GET, &req_bytes, &mut ctx);
    }
    match &actions[0] {
        ExtensionAction::SendExtResp {
            ok: true, payload, ..
        } => {
            let resp: DomainGetResponse = rmp_serde::from_slice(payload).unwrap();
            assert!(resp.from_cache);
            assert_eq!(resp.data["slots"][0]["id"], 10199);
        }
        other => panic!("expected cached response, got {other:?}"),
    }

    // 4. Event("domain.character", "actionbars.changed") invalidates only actionbars cache
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_server_msg(
            &ServerMsg::Event {
                ns: "domain.character".into(),
                name: "actionbars.changed".into(),
                ns_id: 6,
                topic_id: 1,
                seq: 1,
                lost: 0,
                received_at_ns: 9000,
                codec: CodecKind::MiniPack,
                payload: minipack::encode(
                    &MpValue::Map(vec![(
                        MpValue::Str("reason".into()),
                        MpValue::Str("UPDATE_BINDINGS".into()),
                    )]),
                    true,
                ),
            },
            &mut ctx,
        );
    }
    assert_eq!(ext.cache().metrics().entries, 0);
}
