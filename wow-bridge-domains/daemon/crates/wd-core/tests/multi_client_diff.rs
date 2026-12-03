//! Suite 2: Multi-client shared state, scoped subscriptions, incremental delta diffing,
//! conflation throttling, and domain event fanout.

use std::collections::BTreeMap;

use wb_daemon::{DaemonExtension, ExtensionAction, ExtensionContext};
use wb_proto::minipack::{self, MpValue};
use wb_types::input::UplinkMode;
use wb_types::ipc::{ClientLifecycleEvent, GlyphModuleState, ServerMsg, StateSlotEntry};
use wb_types::proto::{CodecKind, StreamMode};
use wd_core::WowDomainsExtension;
use wd_types::{
    DomainEventEnvelope, DomainGetRequest, DomainGetResponse, DomainStatePayload,
    SubscribeRequest, SubscribeResponse, CHANNEL_DOMAIN_DELTA, CHANNEL_DOMAIN_EVENT,
    CHANNEL_DOMAIN_GET, CHANNEL_DOMAIN_SNAPSHOT, CHANNEL_DOMAIN_SUBSCRIBE,
};

fn state_frame(slots: Vec<StateSlotEntry>) -> ServerMsg {
    ServerMsg::StateFrame {
        fast_seq: 1,
        captured_at_ns: 1000,
        chat_open: false,
        cmd_box_open: false,
        slots,
    }
}

fn slot(ns: &str, name: &str, val: MpValue) -> StateSlotEntry {
    StateSlotEntry {
        ns: ns.into(),
        name: name.into(),
        ns_id: 1,
        slot_id: 1,
        codec: CodecKind::MiniPack,
        payload: minipack::encode(&val, true),
    }
}

fn send_ext<T: serde::Serialize>(
    ext: &mut WowDomainsExtension,
    client_id: u64,
    req_id: u64,
    channel: &str,
    body: &T,
) -> Vec<ExtensionAction> {
    let mut actions = Vec::new();
    let mut ctx = ExtensionContext {
        uplink_mode: UplinkMode::ReadOnly,
        actions: &mut actions,
    };
    let bytes = rmp_serde::to_vec_named(body).unwrap();
    ext.on_ext_request(client_id, req_id, channel, &bytes, &mut ctx);
    actions
}

#[test]
fn multi_client_scoped_snapshot_and_incremental_deltas() {
    let mut ext = WowDomainsExtension::new();
    let mut actions = Vec::new();

    // Connect two clients: client 1 (combat only), client 2 (wildcard "*")
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_client_lifecycle(
            ClientLifecycleEvent::Connected {
                client_id: 1,
                client_name: "combat-bot".into(),
                sdk_version: "0.1.0".into(),
            },
            &mut ctx,
        );
        ext.on_client_lifecycle(
            ClientLifecycleEvent::Connected {
                client_id: 2,
                client_name: "overlay".into(),
                sdk_version: "0.1.0".into(),
            },
            &mut ctx,
        );

        // Seed initial core.hub + combat.casting + world.zone
        ext.on_server_msg(
            &state_frame(vec![
                slot(
                    "domain.core",
                    "hub",
                    MpValue::Array(vec![
                        MpValue::UInt(1),
                        MpValue::Str("Hero".into()),
                        MpValue::Str("Illidan".into()),
                        MpValue::UInt(0),
                    ]),
                ),
                slot(
                    "domain.combat",
                    "casting",
                    MpValue::Array(vec![
                        MpValue::UInt(1),
                        MpValue::UInt(133),
                        MpValue::Str("Fireball".into()),
                        MpValue::UInt(1000),
                        MpValue::UInt(2500),
                    ]),
                ),
                slot(
                    "domain.world",
                    "zone",
                    MpValue::Array(vec![
                        MpValue::UInt(2339),
                        MpValue::Str("Dornogal".into()),
                        MpValue::Str("".into()),
                        MpValue::Str("".into()),
                        MpValue::UInt(0),
                        MpValue::UInt(0),
                        MpValue::UInt(1),
                    ]),
                ),
            ]),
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
                            MpValue::Array(vec![
                                MpValue::Str("combat".into()),
                                MpValue::Str("world".into()),
                            ]),
                        ),
                        (
                            MpValue::Str("c".into()),
                            MpValue::Map(vec![
                                (
                                    MpValue::Str("combat".into()),
                                    MpValue::Array(vec![MpValue::Str("casting".into())]),
                                ),
                                (
                                    MpValue::Str("world".into()),
                                    MpValue::Array(vec![
                                        MpValue::Str("zone".into()),
                                        MpValue::Str("nav".into()),
                                    ]),
                                ),
                            ]),
                        ),
                        (MpValue::Str("a".into()), MpValue::Map(vec![])),
                    ]),
                    true,
                ),
            },
            &mut ctx,
        );
    }

    // Client 1 subscribes ONLY to ["combat"]
    let act1 = send_ext(
        &mut ext,
        1,
        10,
        CHANNEL_DOMAIN_SUBSCRIBE,
        &SubscribeRequest {
            domains: vec!["combat".into()],
            include_events: true,
            push_min_interval_ms: 0,
        },
    );
    assert!(matches!(
        act1[0],
        ExtensionAction::SendExtResp {
            client_id: 1,
            client_req_id: 10,
            ok: true,
            ..
        }
    ));
    let sub_resp1: SubscribeResponse = match &act1[0] {
        ExtensionAction::SendExtResp { payload, .. } => rmp_serde::from_slice(payload).unwrap(),
        _ => unreachable!(),
    };
    assert_eq!(sub_resp1.subscribed, vec!["combat"]);

    let snap1: DomainStatePayload = match &act1[1] {
        ExtensionAction::SendExtEvent {
            client_id: 1,
            channel,
            payload,
            ..
        } => {
            assert_eq!(channel, CHANNEL_DOMAIN_SNAPSHOT);
            rmp_serde::from_slice(payload).unwrap()
        }
        other => panic!("expected snapshot for client 1, got {other:?}"),
    };
    assert!(snap1.combat.as_ref().unwrap().casting.is_some());
    assert!(snap1.world.is_none());
    assert!(snap1.core.is_none());

    // Client 2 subscribes to ["*"]
    let act2 = send_ext(
        &mut ext,
        2,
        20,
        CHANNEL_DOMAIN_SUBSCRIBE,
        &SubscribeRequest {
            domains: vec!["*".into()],
            include_events: true,
            push_min_interval_ms: 0,
        },
    );
    let snap2: DomainStatePayload = match &act2[1] {
        ExtensionAction::SendExtEvent {
            client_id: 2,
            channel,
            payload,
            ..
        } => {
            assert_eq!(channel, CHANNEL_DOMAIN_SNAPSHOT);
            rmp_serde::from_slice(payload).unwrap()
        }
        other => panic!("expected snapshot for client 2, got {other:?}"),
    };
    assert!(snap2.core.as_ref().unwrap().hub.is_some());
    assert!(snap2.combat.as_ref().unwrap().casting.is_some());
    assert!(snap2.world.as_ref().unwrap().zone.is_some());

    // Mutate world.nav -> ONLY client 2 should receive domain.delta, containing ONLY world.nav!
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_server_msg(
            &state_frame(vec![slot(
                "domain.world",
                "nav",
                MpValue::Array(vec![
                    MpValue::UInt(5025),
                    MpValue::UInt(6140),
                    MpValue::UInt(1570),
                    MpValue::UInt(70),
                    MpValue::UInt(1),
                ]),
            )]),
            &mut ctx,
        );
    }
    assert_eq!(actions.len(), 1);
    match &actions[0] {
        ExtensionAction::SendExtEvent {
            client_id,
            channel,
            payload,
            ..
        } => {
            assert_eq!(*client_id, 2);
            assert_eq!(channel, CHANNEL_DOMAIN_DELTA);
            let delta: DomainStatePayload = rmp_serde::from_slice(payload).unwrap();
            assert!(delta.world.as_ref().unwrap().nav.is_some());
            assert!(delta.world.as_ref().unwrap().zone.is_none());
            assert!(delta.combat.is_none());
            assert!(delta.core.is_none());
        }
        other => panic!("unexpected action: {other:?}"),
    }

    // Mutate combat via GlyphDelta -> BOTH client 1 and client 2 receive combat.vitals delta!
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        let mut updated = BTreeMap::new();
        updated.insert(
            "dom_v".into(),
            GlyphModuleState {
                complete: true,
                rows: vec![vec![
                    Some("p".into()),
                    Some("1000".into()),
                    Some("2000".into()),
                    Some("50".into()),
                    Some("100".into()),
                ]],
            },
        );
        ext.on_server_msg(
            &ServerMsg::GlyphDelta {
                base_rev: 0,
                rev: 1,
                captured_at_ns: 2000,
                available: true,
                updated,
                removed: Vec::new(),
            },
            &mut ctx,
        );
    }
    assert_eq!(actions.len(), 2);
    for act in &actions {
        match act {
            ExtensionAction::SendExtEvent {
                channel, payload, ..
            } => {
                assert_eq!(channel, CHANNEL_DOMAIN_DELTA);
                let delta: DomainStatePayload = rmp_serde::from_slice(payload).unwrap();
                assert_eq!(
                    delta.combat.unwrap().vitals.unwrap().player.hp,
                    Some(1000)
                );
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    // Emit combat.cast event -> both client 1 and client 2 receive domain.event!
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_server_msg(
            &ServerMsg::Event {
                ns: "domain.combat".into(),
                name: "cast".into(),
                ns_id: 2,
                topic_id: 1,
                seq: 7,
                lost: 0,
                received_at_ns: 3000,
                codec: CodecKind::MiniPack,
                payload: minipack::encode(
                    &MpValue::Map(vec![
                        (MpValue::Str("unit".into()), MpValue::Str("player".into())),
                        (MpValue::Str("kind".into()), MpValue::Str("succeeded".into())),
                        (MpValue::Str("spell_id".into()), MpValue::UInt(133)),
                        (MpValue::Str("spell_name".into()), MpValue::Str("Fireball".into())),
                    ]),
                    true,
                ),
            },
            &mut ctx,
        );
    }
    assert_eq!(actions.len(), 2);
    for act in &actions {
        match act {
            ExtensionAction::SendExtEvent {
                channel, payload, ..
            } => {
                assert_eq!(channel, CHANNEL_DOMAIN_EVENT);
                let env: DomainEventEnvelope = rmp_serde::from_slice(payload).unwrap();
                assert_eq!(env.event, "combat.cast");
                assert_eq!(env.seq, 7);
                assert_eq!(env.data["spell_id"], 133);
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    // One-shot domain.get(method="state") reads live memory without uplink
    let state_act = send_ext(
        &mut ext,
        1,
        11,
        CHANNEL_DOMAIN_GET,
        &DomainGetRequest {
            domain: "world".into(),
            capability: "nav".into(),
            method: "state".into(),
            ..DomainGetRequest::default()
        },
    );
    match &state_act[0] {
        ExtensionAction::SendExtResp {
            ok: true, payload, ..
        } => {
            let resp: DomainGetResponse = rmp_serde::from_slice(payload).unwrap();
            assert!(resp.from_cache);
            assert_eq!(resp.data["pos_x"], 50.25);
        }
        other => panic!("unexpected state get resp: {other:?}"),
    }
}

#[test]
fn push_min_interval_conflates_rapid_updates_and_epoch_broadcasts_snapshot() {
    let mut ext = WowDomainsExtension::new();

    // Subscribe client 1 with push_min_interval_ms = 40ms
    let _ = send_ext(
        &mut ext,
        1,
        1,
        CHANNEL_DOMAIN_SUBSCRIBE,
        &SubscribeRequest {
            domains: vec!["world".into()],
            include_events: false,
            push_min_interval_ms: 40,
        },
    );

    // Emit 2 rapid world.nav updates within the 40ms window -> neither pushes immediately!
    let mut actions = Vec::new();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_server_msg(
            &state_frame(vec![slot(
                "domain.world",
                "nav",
                MpValue::Array(vec![
                    MpValue::UInt(1000),
                    MpValue::UInt(2000),
                    MpValue::UInt(0),
                    MpValue::UInt(70),
                    MpValue::UInt(1),
                ]),
            )]),
            &mut ctx,
        );
        ext.on_server_msg(
            &state_frame(vec![slot(
                "domain.world",
                "nav",
                MpValue::Array(vec![
                    MpValue::UInt(3300),
                    MpValue::UInt(4400),
                    MpValue::UInt(0),
                    MpValue::UInt(70),
                    MpValue::UInt(1),
                ]),
            )]),
            &mut ctx,
        );
    }
    assert!(
        actions.is_empty(),
        "throttled updates within push_min_interval_ms must be conflated"
    );

    // Wait >40ms and tick -> single conflated delta with latest (33.0, 44.0) arrives!
    std::thread::sleep(std::time::Duration::from_millis(50));
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_tick(&mut ctx);
    }
    assert_eq!(actions.len(), 1);
    match &actions[0] {
        ExtensionAction::SendExtEvent {
            client_id: 1,
            channel,
            payload,
            ..
        } => {
            assert_eq!(channel, CHANNEL_DOMAIN_DELTA);
            let delta: DomainStatePayload = rmp_serde::from_slice(payload).unwrap();
            let nav = delta.world.unwrap().nav.unwrap();
            assert_eq!(nav.pos_x, Some(33.0));
            assert_eq!(nav.pos_y, Some(44.0));
        }
        other => panic!("expected conflated delta, got {other:?}"),
    }

    // Epoch change resets store and broadcasts fresh domain.snapshot to subscriber.
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_epoch_changed(&mut ctx);
    }
    assert!(actions.iter().any(|a| matches!(
        a,
        ExtensionAction::SendExtEvent {
            client_id: 1,
            channel,
            ..
        } if channel == CHANNEL_DOMAIN_SNAPSHOT
    )));
}
