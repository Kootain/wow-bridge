//! Suite 4: WriteArbiter FIFO serialization, Interactive ref-counting & ReadOnly restoration,
//! manual Interactive safety net, Kill Switch abort, TIMEOUT_UNCERTAIN passthrough, and disconnect cleanup.

use serde_json::json;
use wb_daemon::{DaemonExtension, ExtensionAction, ExtensionContext};
use wb_proto::minipack::{self, MpValue};
use wb_types::input::UplinkMode;
use wb_types::ipc::{ClientLifecycleEvent, ControlAction, ServerMsg, StateSlotEntry};
use wb_types::proto::{CodecKind, ResponseStatus, StreamMode};
use wd_core::WowDomainsExtension;
use wd_types::{
    DomainActionRequest, DomainActionResponse, DomainSessionRequest, SessionOp,
    CHANNEL_DOMAIN_ACTION, CHANNEL_DOMAIN_SESSION,
};

fn seed_hub(ext: &mut WowDomainsExtension, loaded: &[&str], active: &[(&str, &[&str])]) {
    let mut actions = Vec::new();
    let mut ctx = ExtensionContext {
        uplink_mode: UplinkMode::ReadOnly,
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

    let loaded_mp = MpValue::Array(loaded.iter().map(|&s| MpValue::Str(s.into())).collect());
    let caps_mp = MpValue::Map(
        active
            .iter()
            .map(|(dom, caps)| {
                (
                    MpValue::Str((*dom).into()),
                    MpValue::Array(caps.iter().map(|&c| MpValue::Str(c.into())).collect()),
                )
            })
            .collect(),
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
                    (MpValue::Str("d".into()), loaded_mp),
                    (MpValue::Str("c".into()), caps_mp),
                    (MpValue::Str("a".into()), MpValue::Map(vec![])),
                ]),
                true,
            ),
        },
        &mut ctx,
    );
}

fn action_req(domain: &str, cap: &str, method: &str, auto_interactive: bool) -> Vec<u8> {
    rmp_serde::to_vec_named(&DomainActionRequest {
        domain: domain.into(),
        capability: cap.into(),
        method: method.into(),
        params: json!({}),
        auto_interactive,
        allow_hardware_click: false,
        timeout_ms: 5_000,
        lock_timeout_ms: 3_000,
    })
    .unwrap()
}

#[test]
fn preflight_dependency_checks_enforce_hub_domain_and_capability() {
    let mut ext = WowDomainsExtension::new();
    let mut actions = Vec::new();

    // 1. Before core.hub arrives -> CORE_HUB_UNAVAILABLE
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_ext_request(
            1,
            1,
            CHANNEL_DOMAIN_ACTION,
            &action_req("inventory", "actions", "bags.sort", true),
            &mut ctx,
        );
    }
    assert!(matches!(
        &actions[0],
        ExtensionAction::SendExtResp {
            ok: false,
            error_code: Some(c),
            ..
        } if c == "CORE_HUB_UNAVAILABLE"
    ));

    // 2. Hub loaded without inventory -> DOMAIN_NOT_LOADED
    seed_hub(&mut ext, &["combat"], &[("combat", &["casting"])]);
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_ext_request(
            1,
            2,
            CHANNEL_DOMAIN_ACTION,
            &action_req("inventory", "actions", "bags.sort", true),
            &mut ctx,
        );
    }
    assert!(matches!(
        &actions[0],
        ExtensionAction::SendExtResp {
            ok: false,
            error_code: Some(c),
            ..
        } if c == "DOMAIN_NOT_LOADED"
    ));

    // 3. Inventory loaded, but inventory.actions not active -> CAPABILITY_NOT_ACTIVE
    seed_hub(&mut ext, &["inventory"], &[("inventory", &["summary"])]);
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_ext_request(
            1,
            3,
            CHANNEL_DOMAIN_ACTION,
            &action_req("inventory", "actions", "bags.sort", true),
            &mut ctx,
        );
    }
    assert!(matches!(
        &actions[0],
        ExtensionAction::SendExtResp {
            ok: false,
            error_code: Some(c),
            ..
        } if c == "CAPABILITY_NOT_ACTIVE"
    ));

    // 4. Core control-plane methods are exempt once core.hub is ready.
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_ext_request(
            1,
            4,
            CHANNEL_DOMAIN_ACTION,
            &action_req("core", "registry", "app.stop_all", true),
            &mut ctx,
        );
    }
    assert!(actions
        .iter()
        .any(|a| matches!(a, ExtensionAction::LocalCall { ns, method, .. } if ns == "domain.core" && method == "app.stop_all")));
}

#[test]
fn concurrent_actions_serialize_fifo_and_restore_readonly() {
    let mut ext = WowDomainsExtension::new();
    seed_hub(&mut ext, &["inventory"], &[("inventory", &["actions"])]);

    let mut actions = Vec::new();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_ext_request(
            1,
            10,
            CHANNEL_DOMAIN_ACTION,
            &action_req("inventory", "actions", "bags.sort", true),
            &mut ctx,
        );
        // Second client enqueues while first is in-flight!
        ext.on_ext_request(
            2,
            20,
            CHANNEL_DOMAIN_ACTION,
            &action_req("inventory", "actions", "bank.deposit_reagents", true),
            &mut ctx,
        );
    }

    // Must elevate ReadOnly -> Interactive once, and start ONLY client 1's LocalCall.
    assert!(actions.iter().any(|a| matches!(
        a,
        ExtensionAction::LocalControl {
            action: ControlAction::SetInteractive
        }
    )));
    let calls: Vec<(u64, String)> = actions
        .iter()
        .filter_map(|a| match a {
            ExtensionAction::LocalCall {
                local_req_id,
                method,
                ..
            } => Some((*local_req_id, method.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "bags.sort");
    assert_eq!(ext.arbiter().status().queue_len, 1);
    assert_eq!(ext.arbiter().interactive_refs(), 1);

    // Finish client 1's call -> client 2's call starts immediately, STILL Interactive (no SetReadonly yet).
    let req1 = calls[0].0;
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_local_rpc_msg(
            ServerMsg::CallResult {
                client_req_id: req1,
                status: ResponseStatus::Ok,
                codec: CodecKind::MiniPack,
                payload: minipack::encode(&MpValue::Map(vec![]), true),
                error: None,
                rtt_ms: 55.0,
            },
            &mut ctx,
        );
    }
    assert!(actions.iter().any(|a| matches!(
        a,
        ExtensionAction::SendExtResp {
            client_id: 1,
            client_req_id: 10,
            ok: true,
            ..
        }
    )));
    assert!(!actions.iter().any(|a| matches!(
        a,
        ExtensionAction::LocalControl {
            action: ControlAction::SetReadonly
        }
    )));
    let req2 = actions
        .iter()
        .find_map(|a| match a {
            ExtensionAction::LocalCall {
                local_req_id,
                method,
                ..
            } if method == "bank.deposit_reagents" => Some(*local_req_id),
            _ => None,
        })
        .expect("second queued call must start after first finishes");

    // Finish client 2's call with TimeoutUncertain -> passthrough TIMEOUT_UNCERTAIN, NO retry, AND SetReadonly!
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_local_rpc_msg(
            ServerMsg::CallResult {
                client_req_id: req2,
                status: ResponseStatus::TimeoutUncertain,
                codec: CodecKind::MiniPack,
                payload: Vec::new(),
                error: Some("idle timeout".into()),
                rtt_ms: 5000.0,
            },
            &mut ctx,
        );
    }
    let resp2 = actions
        .iter()
        .find_map(|a| match a {
            ExtensionAction::SendExtResp {
                client_id: 2,
                client_req_id: 20,
                ok,
                error_code,
                payload,
                ..
            } => Some((*ok, error_code.clone(), payload.clone())),
            _ => None,
        })
        .expect("client 2 must receive TIMEOUT_UNCERTAIN");
    assert!(!resp2.0);
    assert_eq!(resp2.1.as_deref(), Some("TIMEOUT_UNCERTAIN"));
    let body2: DomainActionResponse = rmp_serde::from_slice(&resp2.2).unwrap();
    assert_eq!(body2.code, "TIMEOUT_UNCERTAIN");

    assert!(
        actions.iter().any(|a| matches!(
            a,
            ExtensionAction::LocalControl {
                action: ControlAction::SetReadonly
            }
        )),
        "interactive_refs reaching 0 must automatically restore ReadOnly"
    );
    assert_eq!(ext.arbiter().interactive_refs(), 0);
}

#[test]
fn manual_interactive_is_not_downgraded_after_write() {
    let mut ext = WowDomainsExtension::new();
    seed_hub(&mut ext, &["inventory"], &[("inventory", &["actions"])]);

    let mut actions = Vec::new();
    {
        let mut ctx = ExtensionContext {
            // User manually switched tray to Interactive beforehand!
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_ext_request(
            1,
            1,
            CHANNEL_DOMAIN_ACTION,
            &action_req("inventory", "actions", "bags.sort", true),
            &mut ctx,
        );
    }
    let req_id = actions
        .iter()
        .find_map(|a| match a {
            ExtensionAction::LocalCall { local_req_id, .. } => Some(*local_req_id),
            _ => None,
        })
        .unwrap();

    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_local_rpc_msg(
            ServerMsg::CallResult {
                client_req_id: req_id,
                status: ResponseStatus::Ok,
                codec: CodecKind::MiniPack,
                payload: Vec::new(),
                error: None,
                rtt_ms: 20.0,
            },
            &mut ctx,
        );
    }
    assert!(
        !actions.iter().any(|a| matches!(
            a,
            ExtensionAction::LocalControl {
                action: ControlAction::SetReadonly
            }
        )),
        "must NOT downgrade manually enabled Interactive mode to ReadOnly"
    );
}

#[test]
fn kill_switch_aborts_active_and_queued_writes_immediately() {
    let mut ext = WowDomainsExtension::new();
    seed_hub(&mut ext, &["inventory"], &[("inventory", &["actions"])]);

    let mut actions = Vec::new();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_ext_request(
            1,
            1,
            CHANNEL_DOMAIN_ACTION,
            &action_req("inventory", "actions", "bags.sort", true),
            &mut ctx,
        );
        ext.on_ext_request(
            2,
            2,
            CHANNEL_DOMAIN_ACTION,
            &action_req("inventory", "actions", "bags.sort", true),
            &mut ctx,
        );
    }
    assert_eq!(ext.arbiter().interactive_refs(), 1);
    assert_eq!(ext.arbiter().status().queue_len, 1);

    // Hardware Kill Switch triggers ReadOnly!
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_uplink_mode_changed(UplinkMode::ReadOnly, &mut ctx);
    }

    let aborted: Vec<(u64, String)> = actions
        .iter()
        .filter_map(|a| match a {
            ExtensionAction::SendExtResp {
                client_id,
                ok: false,
                error_code: Some(code),
                ..
            } => Some((*client_id, code.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        aborted,
        vec![
            (1, "KILL_SWITCH_TRIGGERED".into()),
            (2, "KILL_SWITCH_TRIGGERED".into()),
        ]
    );
    assert_eq!(ext.arbiter().interactive_refs(), 0);
    assert!(ext.arbiter().status().holder_client_id.is_none());
    assert_eq!(ext.arbiter().status().queue_len, 0);
}

#[test]
fn disconnect_releases_interactive_lease_and_auto_stops_unbound_app() {
    let mut ext = WowDomainsExtension::new();
    seed_hub(&mut ext, &["inventory"], &[("inventory", &["actions"])]);

    let mut actions = Vec::new();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_client_lifecycle(
            ClientLifecycleEvent::Connected {
                client_id: 10,
                client_name: "script-a".into(),
                sdk_version: "0.1.0".into(),
            },
            &mut ctx,
        );
        // Acquire long-lived interactive lease
        let acq = rmp_serde::to_vec_named(&DomainSessionRequest {
            op: SessionOp::AcquireInteractive,
            role: None,
            app_id: None,
            auto_stop_on_disconnect: false,
        })
        .unwrap();
        ext.on_ext_request(10, 1, CHANNEL_DOMAIN_SESSION, &acq, &mut ctx);

        // Bind app with auto_stop_on_disconnect = true
        let bind = rmp_serde::to_vec_named(&DomainSessionRequest {
            op: SessionOp::BindApp,
            role: None,
            app_id: Some("demo.phase1".into()),
            auto_stop_on_disconnect: true,
        })
        .unwrap();
        ext.on_ext_request(10, 2, CHANNEL_DOMAIN_SESSION, &bind, &mut ctx);
    }
    assert_eq!(ext.arbiter().interactive_refs(), 1);
    assert!(actions.iter().any(|a| matches!(
        a,
        ExtensionAction::LocalControl {
            action: ControlAction::SetInteractive
        }
    )));

    // Client 10 disconnects abruptly -> lease released -> SetReadonly, then re-elevated
    // SetInteractive BEFORE auto app.stop, and restored to ReadOnly once app.stop finishes!
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_client_lifecycle(ClientLifecycleEvent::Disconnected { client_id: 10 }, &mut ctx);
    }
    let pos_ro = actions
        .iter()
        .position(|a| matches!(a, ExtensionAction::LocalControl { action: ControlAction::SetReadonly }))
        .expect("lease release must emit SetReadonly");
    let pos_int = actions
        .iter()
        .position(|a| matches!(a, ExtensionAction::LocalControl { action: ControlAction::SetInteractive }))
        .expect("auto-stop must re-elevate to Interactive after SetReadonly");
    let pos_call = actions
        .iter()
        .position(|a| matches!(a, ExtensionAction::LocalCall { ns, method, .. } if ns == "domain.core" && method == "app.stop"))
        .expect("must emit LocalCall app.stop");
    assert!(pos_ro < pos_int && pos_int < pos_call, "action ordering must be SetReadonly -> SetInteractive -> LocalCall(app.stop)");

    let (stop_req_id, stop_params_raw) = actions
        .iter()
        .find_map(|a| match a {
            ExtensionAction::LocalCall {
                local_req_id,
                ns,
                method,
                params,
                ..
            } if ns == "domain.core" && method == "app.stop" => Some((*local_req_id, params.clone())),
            _ => None,
        })
        .expect("must auto-stop unbound app");
    let stop_params = minipack::decode(&stop_params_raw).unwrap();
    assert_eq!(
        stop_params.map_get("app_id").and_then(MpValue::as_str),
        Some("demo.phase1")
    );

    // Once auto-stop completes, daemon must restore ReadOnly automatically!
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_local_rpc_msg(
            ServerMsg::CallResult {
                client_req_id: stop_req_id,
                status: ResponseStatus::Ok,
                codec: CodecKind::MiniPack,
                payload: Vec::new(),
                error: None,
                rtt_ms: 30.0,
            },
            &mut ctx,
        );
    }
    assert!(actions.iter().any(|a| matches!(
        a,
        ExtensionAction::LocalControl {
            action: ControlAction::SetReadonly
        }
    )));
    assert_eq!(ext.arbiter().interactive_refs(), 0);
}

#[test]
fn queued_non_interactive_action_does_not_piggyback_on_auto_interactive() {
    let mut ext = WowDomainsExtension::new();
    seed_hub(&mut ext, &["inventory"], &[("inventory", &["actions"])]);

    let mut actions = Vec::new();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        // Client 1 elevates ReadOnly -> Interactive via auto_interactive=true
        ext.on_ext_request(
            1,
            1,
            CHANNEL_DOMAIN_ACTION,
            &action_req("inventory", "actions", "bags.sort", true),
            &mut ctx,
        );
        // Client 2 queues with auto_interactive=false
        ext.on_ext_request(
            2,
            2,
            CHANNEL_DOMAIN_ACTION,
            &action_req("inventory", "actions", "bags.sort", false),
            &mut ctx,
        );
    }
    let req1 = actions
        .iter()
        .find_map(|a| match a {
            ExtensionAction::LocalCall { local_req_id, .. } => Some(*local_req_id),
            _ => None,
        })
        .unwrap();

    // When Client 1 finishes, daemon must revert to ReadOnly and reject Client 2 with READONLY_MODE!
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_local_rpc_msg(
            ServerMsg::CallResult {
                client_req_id: req1,
                status: ResponseStatus::Ok,
                codec: CodecKind::MiniPack,
                payload: Vec::new(),
                error: None,
                rtt_ms: 25.0,
            },
            &mut ctx,
        );
    }
    assert!(actions.iter().any(|a| matches!(
        a,
        ExtensionAction::LocalControl {
            action: ControlAction::SetReadonly
        }
    )));
    assert!(actions.iter().any(|a| matches!(
        a,
        ExtensionAction::SendExtResp {
            client_id: 2,
            client_req_id: 2,
            ok: false,
            error_code: Some(code),
            ..
        } if code == "READONLY_MODE"
    )));
    assert!(
        !actions.iter().any(|a| matches!(a, ExtensionAction::LocalCall { .. })),
        "non-auto_interactive queued action must not be sent after ReadOnly restoration"
    );
}

#[test]
fn write_lock_timeout_and_shared_app_binding_survives_single_disconnect() {
    let mut ext = WowDomainsExtension::new();
    seed_hub(&mut ext, &["inventory"], &[("inventory", &["actions"])]);

    // Two clients bind the same app; disconnecting client 1 must NOT auto-stop the app.
    let mut actions = Vec::new();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        for cid in [1u64, 2u64] {
            ext.on_client_lifecycle(
                ClientLifecycleEvent::Connected {
                    client_id: cid,
                    client_name: format!("c{cid}"),
                    sdk_version: "0.1.0".into(),
                },
                &mut ctx,
            );
            let bind = rmp_serde::to_vec_named(&DomainSessionRequest {
                op: SessionOp::BindApp,
                role: None,
                app_id: Some("shared.app".into()),
                auto_stop_on_disconnect: true,
            })
            .unwrap();
            ext.on_ext_request(cid, 1, CHANNEL_DOMAIN_SESSION, &bind, &mut ctx);
        }
    }
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::ReadOnly,
            actions: &mut actions,
        };
        ext.on_client_lifecycle(ClientLifecycleEvent::Disconnected { client_id: 1 }, &mut ctx);
    }
    assert!(
        !actions.iter().any(|a| matches!(a, ExtensionAction::LocalCall { method, .. } if method == "app.stop")),
        "app still bound by client 2 must not be stopped"
    );

    // Queue write with 100ms lock_timeout behind an active write -> expires with WRITE_LOCK_TIMEOUT!
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_ext_request(
            2,
            10,
            CHANNEL_DOMAIN_ACTION,
            &action_req("inventory", "actions", "bags.sort", true),
            &mut ctx,
        );
        let short_timeout_req = rmp_serde::to_vec_named(&DomainActionRequest {
            domain: "inventory".into(),
            capability: "actions".into(),
            method: "bags.sort".into(),
            params: json!({}),
            auto_interactive: true,
            allow_hardware_click: false,
            timeout_ms: 5_000,
            lock_timeout_ms: 100,
        })
        .unwrap();
        ext.on_ext_request(3, 30, CHANNEL_DOMAIN_ACTION, &short_timeout_req, &mut ctx);
    }
    std::thread::sleep(std::time::Duration::from_millis(120));
    actions.clear();
    {
        let mut ctx = ExtensionContext {
            uplink_mode: UplinkMode::Interactive,
            actions: &mut actions,
        };
        ext.on_tick(&mut ctx);
    }
    assert!(actions.iter().any(|a| matches!(
        a,
        ExtensionAction::SendExtResp {
            client_id: 3,
            client_req_id: 30,
            ok: false,
            error_code: Some(code),
            ..
        } if code == "WRITE_LOCK_TIMEOUT"
    )));
}
