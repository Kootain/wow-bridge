//! Suite 5: End-to-end in-process daemon integration test launching `run_daemon_with_extension`
//! in synthetic capture mode and verifying Low-Level + High-Level dual-layer IPC over the same TCP socket.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;
use wb_daemon::{run_daemon_with_extension, DaemonConfig};
use wb_ipc::{read_frame, write_frame};
use wb_proto::minipack::{self, MpValue};
use wb_tray::HeadlessTray;
use wb_types::capture::CaptureBackendKind;
use wb_types::input::UplinkMode;
use wb_types::ipc::{ClientMsg, ControlAction, QueryItemReq, ServerMsg};
use wb_types::proto::{CodecKind, ResponseStatus};
use wd_core::WowDomainsExtension;
use wd_types::{
    AckExpectation, ActionTarget, CastIntent, CombatDispatchAck, CombatDispatchRequest,
    DispatchOutcome, DispatchPolicy, DispatchReceipt, DispatcherStatus, DomainInfoResponse,
    DomainSessionRequest, DomainSessionResponse, DomainStatePayload, FireTiming, SessionOp,
    SubscribeRequest, SubscribeResponse, CHANNEL_COMBAT_DISPATCH, CHANNEL_COMBAT_DISPATCH_RECEIPT,
    CHANNEL_DOMAIN_DELTA, CHANNEL_DOMAIN_INFO, CHANNEL_DOMAIN_SESSION, CHANNEL_DOMAIN_SNAPSHOT,
    CHANNEL_DOMAIN_SUBSCRIBE,
};

fn temp_discovery_path(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "wd_e2e_{tag}_{}_{}.json",
        std::process::id(),
        nanos
    ))
}

async fn recv_until<F>(sock: &mut TcpStream, dur: Duration, mut pred: F) -> ServerMsg
where
    F: FnMut(&ServerMsg) -> bool,
{
    timeout(dur, async {
        loop {
            let msg: ServerMsg = read_frame(sock)
                .await
                .expect("read_frame io")
                .expect("unexpected EOF");
            if pred(&msg) {
                return msg;
            }
        }
    })
    .await
    .expect("timed out waiting for expected ServerMsg")
}

#[tokio::test]
async fn dual_layer_ipc_low_level_and_high_level_over_same_tcp_connection() {
    let disc_path = temp_discovery_path("dual_layer");
    let cfg = DaemonConfig {
        capture_kind: CaptureBackendKind::Synthetic,
        ipc_port: 0,
        discovery_path: Some(disc_path.clone()),
        uplink_mode: UplinkMode::ReadOnly,
        no_tray: true,
        no_lock: false,
        target_fps: 120,
        log_level: "warn".into(),
        synthetic_drop_chunk: false,
        ..DaemonConfig::default()
    };

    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let (ready_tx, ready_rx) = oneshot::channel();

    let daemon_task = tokio::spawn(async move {
        run_daemon_with_extension(
            cfg,
            Box::new(HeadlessTray),
            None,
            shutdown_rx,
            Some(ready_tx),
            Some(Box::new(WowDomainsExtension::new())),
        )
        .await
    });

    let started = timeout(Duration::from_secs(5), ready_rx)
        .await
        .expect("daemon start timeout")
        .expect("daemon ready");

    // Client A: Hybrid client (uses BOTH Low-Level and High-Level over one TCP connection).
    let mut sock_a = TcpStream::connect(&started.endpoint).await.unwrap();
    sock_a.set_nodelay(true).unwrap();
    write_frame(
        &mut sock_a,
        &ClientMsg::Hello {
            token: started.token.clone(),
            client_name: "hybrid-app".into(),
            sdk_version: "0.2.0".into(),
            defer_initial_replay: false,
        },
    )
    .await
    .unwrap();
    let ack_a: ServerMsg = read_frame(&mut sock_a).await.unwrap().unwrap();
    assert!(matches!(ack_a, ServerMsg::HelloAck { ok: true, .. }));

    // 1. Low-Level Ping/Pong + StateFrame reception from synthetic optical sim.
    write_frame(&mut sock_a, &ClientMsg::Ping { seq: 42 })
        .await
        .unwrap();
    let pong = recv_until(&mut sock_a, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::Pong { seq: 42 })
    })
    .await;
    assert_eq!(pong, ServerMsg::Pong { seq: 42 });

    let sf = recv_until(&mut sock_a, Duration::from_secs(3), |m| {
        matches!(m, ServerMsg::StateFrame { slots, .. } if !slots.is_empty())
    })
    .await;
    assert!(matches!(sf, ServerMsg::StateFrame { .. }));

    // 2. High-Level domain.subscribe on the SAME connection!
    write_frame(
        &mut sock_a,
        &ClientMsg::Ext {
            client_req_id: 1,
            channel: CHANNEL_DOMAIN_SUBSCRIBE.into(),
            payload: rmp_serde::to_vec_named(&SubscribeRequest {
                domains: vec!["*".into()],
                include_events: true,
                push_min_interval_ms: 0,
            })
            .unwrap(),
        },
    )
    .await
    .unwrap();
    let sub_resp = recv_until(&mut sock_a, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::ExtResp { client_req_id: 1, .. })
    })
    .await;
    match sub_resp {
        ServerMsg::ExtResp {
            ok: true, payload, ..
        } => {
            let sr: SubscribeResponse = rmp_serde::from_slice(&payload).unwrap();
            assert_eq!(sr.subscribed, vec!["*"]);
        }
        other => panic!("unexpected subscribe resp: {other:?}"),
    }

    let snap_ev = recv_until(&mut sock_a, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::ExtEvent { channel, .. } if channel == CHANNEL_DOMAIN_SNAPSHOT)
    })
    .await;
    match snap_ev {
        ServerMsg::ExtEvent { payload, .. } => {
            let snap: DomainStatePayload = rmp_serde::from_slice(&payload).unwrap();
            let clients = snap.core.unwrap().external_clients.unwrap();
            assert_eq!(clients.len(), 1);
            assert_eq!(clients[0].client_name, "hybrid-app");
        }
        _ => unreachable!(),
    }

    // 3. Client B: Pure High-Level client (`defer_initial_replay=true`, Low-Level streams off).
    let mut sock_b = TcpStream::connect(&started.endpoint).await.unwrap();
    sock_b.set_nodelay(true).unwrap();
    write_frame(
        &mut sock_b,
        &ClientMsg::Hello {
            token: started.token.clone(),
            client_name: "overlay-hl".into(),
            sdk_version: "0.2.0".into(),
            defer_initial_replay: true,
        },
    )
    .await
    .unwrap();
    let ack_b: ServerMsg = read_frame(&mut sock_b).await.unwrap().unwrap();
    assert!(matches!(ack_b, ServerMsg::HelloAck { ok: true, .. }));
    write_frame(
        &mut sock_b,
        &ClientMsg::Subscribe {
            namespaces: Vec::new(),
            include_state: false,
            include_events: false,
            include_streams: false,
            include_aux_roi: false,
            include_glyph: false,
            include_status: false,
        },
    )
    .await
    .unwrap();

    // Client A immediately sees Client B appear via `domain.delta` (`core.external_clients`)!
    let delta_b_join = recv_until(&mut sock_a, Duration::from_secs(2), |m| {
        if let ServerMsg::ExtEvent {
            channel, payload, ..
        } = m
        {
            if channel == CHANNEL_DOMAIN_DELTA {
                if let Ok(d) = rmp_serde::from_slice::<DomainStatePayload>(payload) {
                    return d
                        .core
                        .and_then(|c| c.external_clients)
                        .is_some_and(|list| list.len() == 2);
                }
            }
        }
        false
    })
    .await;
    assert!(matches!(delta_b_join, ServerMsg::ExtEvent { .. }));

    // 4. Client B acquires an Interactive session lease -> daemon transitions to Interactive!
    write_frame(
        &mut sock_b,
        &ClientMsg::Ext {
            client_req_id: 10,
            channel: CHANNEL_DOMAIN_SESSION.into(),
            payload: rmp_serde::to_vec_named(&DomainSessionRequest {
                op: SessionOp::AcquireInteractive,
                role: None,
                app_id: None,
                auto_stop_on_disconnect: false,
            })
            .unwrap(),
        },
    )
    .await
    .unwrap();
    let sess_resp = recv_until(&mut sock_b, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::ExtResp { client_req_id: 10, .. })
    })
    .await;
    match sess_resp {
        ServerMsg::ExtResp {
            ok: true, payload, ..
        } => {
            let sr: DomainSessionResponse = rmp_serde::from_slice(&payload).unwrap();
            assert_eq!(sr.interactive_refs, 1);
        }
        other => panic!("unexpected session resp: {other:?}"),
    }

    // Now Client A executes a Low-Level Query("demo", "ping") over the same connection!
    write_frame(
        &mut sock_a,
        &ClientMsg::Query {
            client_req_id: 99,
            items: vec![QueryItemReq {
                ns: "demo".into(),
                method: "ping".into(),
                params: minipack::encode(&MpValue::Str("dual-layer-ok".into()), true),
                codec: CodecKind::MiniPack,
            }],
            idle_timeout_ms: 3_000,
            max_retries: 2,
            retry_on_chunk_loss: true,
            max_sack_rounds: 0,
        },
    )
    .await
    .unwrap();
    let q_resp = recv_until(&mut sock_a, Duration::from_secs(5), |m| {
        matches!(m, ServerMsg::QueryResult { client_req_id: 99, .. })
    })
    .await;
    match q_resp {
        ServerMsg::QueryResult { results, .. } => {
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].status, ResponseStatus::Ok);
            let decoded = minipack::decode(&results[0].payload).unwrap();
            assert_eq!(
                decoded.map_get("echo").and_then(MpValue::as_str),
                Some("dual-layer-ok")
            );
        }
        _ => unreachable!(),
    }

    // 5. Abruptly drop Client B -> daemon cleans up Client B, drops interactive_refs to 0, restores ReadOnly!
    drop(sock_b);

    let delta_b_leave = recv_until(&mut sock_a, Duration::from_secs(2), |m| {
        if let ServerMsg::ExtEvent {
            channel, payload, ..
        } = m
        {
            if channel == CHANNEL_DOMAIN_DELTA {
                if let Ok(d) = rmp_serde::from_slice::<DomainStatePayload>(payload) {
                    return d
                        .core
                        .and_then(|c| c.external_clients)
                        .is_some_and(|list| list.len() == 1);
                }
            }
        }
        false
    })
    .await;
    assert!(matches!(delta_b_leave, ServerMsg::ExtEvent { .. }));

    // Verify via domain.info that uplink_mode is back to "readonly" and interactive_refs == 0.
    write_frame(
        &mut sock_a,
        &ClientMsg::Ext {
            client_req_id: 2,
            channel: CHANNEL_DOMAIN_INFO.into(),
            payload: Vec::new(),
        },
    )
    .await
    .unwrap();
    let info_resp = recv_until(&mut sock_a, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::ExtResp { client_req_id: 2, .. })
    })
    .await;
    match info_resp {
        ServerMsg::ExtResp {
            ok: true, payload, ..
        } => {
            let info: DomainInfoResponse = rmp_serde::from_slice(&payload).unwrap();
            assert_eq!(info.uplink_mode, "readonly");
            assert_eq!(info.write_lock.interactive_refs, 0);
            assert_eq!(info.external_clients.len(), 1);
            assert_eq!(info.external_clients[0].client_name, "hybrid-app");
        }
        other => panic!("unexpected info resp: {other:?}"),
    }

    // Also confirm Low-Level Control still works alongside extension.
    write_frame(
        &mut sock_a,
        &ClientMsg::Control {
            action: ControlAction::SetReadonly,
        },
    )
    .await
    .unwrap();

    // Graceful shutdown removes daemon.json cleanly.
    drop(sock_a);
    let _ = shutdown_tx.send(());
    daemon_task.await.unwrap().unwrap();
    assert!(!disc_path.exists());
}

#[tokio::test]
async fn combat_dispatch_synthetic_e2e_lease_receipt_and_disconnect_abort() {
    let disc_path = temp_discovery_path("combat_dispatch");
    let cfg = DaemonConfig {
        capture_kind: CaptureBackendKind::Synthetic,
        ipc_port: 0,
        discovery_path: Some(disc_path.clone()),
        uplink_mode: UplinkMode::ReadOnly,
        no_tray: true,
        no_lock: false,
        target_fps: 120,
        log_level: "warn".into(),
        synthetic_drop_chunk: false,
        ..DaemonConfig::default()
    };

    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let (ready_tx, ready_rx) = oneshot::channel();
    let daemon_task = tokio::spawn(async move {
        run_daemon_with_extension(
            cfg,
            Box::new(HeadlessTray),
            None,
            shutdown_rx,
            Some(ready_tx),
            Some(Box::new(WowDomainsExtension::new())),
        )
        .await
    });

    let started = timeout(Duration::from_secs(5), ready_rx)
        .await
        .expect("daemon start timeout")
        .expect("daemon ready");

    // Observer client (remains connected to verify status after dispatcher client drops)
    let mut obs = TcpStream::connect(&started.endpoint).await.unwrap();
    obs.set_nodelay(true).unwrap();
    write_frame(
        &mut obs,
        &ClientMsg::Hello {
            token: started.token.clone(),
            client_name: "observer".into(),
            sdk_version: "0.2.0".into(),
            defer_initial_replay: true,
        },
    )
    .await
    .unwrap();
    let _: ServerMsg = read_frame(&mut obs).await.unwrap().unwrap();

    // Wait for synthetic optical lock so LiveUplinkGate admits PressKey
    let mut disp_sock = TcpStream::connect(&started.endpoint).await.unwrap();
    disp_sock.set_nodelay(true).unwrap();
    write_frame(
        &mut disp_sock,
        &ClientMsg::Hello {
            token: started.token.clone(),
            client_name: "wow-sim-e2e".into(),
            sdk_version: "0.2.0".into(),
            defer_initial_replay: false,
        },
    )
    .await
    .unwrap();
    let _: ServerMsg = read_frame(&mut disp_sock).await.unwrap().unwrap();
    let _ = recv_until(&mut disp_sock, Duration::from_secs(3), |m| {
        matches!(m, ServerMsg::StateFrame { slots, .. } if !slots.is_empty())
    })
    .await;

    // 1. Configure relaxed policy for synthetic daemon (no WoW combat vitals glyphs present)
    let cfg_req = CombatDispatchRequest::Configure {
        policy: DispatchPolicy {
            require_target_exists: false,
            require_target_hostile: false,
            require_target_alive: false,
            require_player_alive: false,
            require_glyph_complete: false,
            ..Default::default()
        },
        actionbars: None,
    };
    write_frame(
        &mut disp_sock,
        &ClientMsg::Ext {
            client_req_id: 1,
            channel: CHANNEL_COMBAT_DISPATCH.into(),
            payload: rmp_serde::to_vec_named(&cfg_req).unwrap(),
        },
    )
    .await
    .unwrap();
    let cfg_resp = recv_until(&mut disp_sock, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::ExtResp { client_req_id: 1, .. })
    })
    .await;
    assert!(matches!(cfg_resp, ServerMsg::ExtResp { ok: true, .. }));

    // 2. Submit WITHOUT Interactive lease -> rejected!
    let intent_no_lease = CastIntent {
        intent_id: 1,
        target: ActionTarget::RawKey {
            key: "1".into(),
            modifiers: vec![],
        },
        timing: FireTiming::Immediate,
        ack: AckExpectation::KeySentOnly,
        cancel_guard: None,
        follow_up: None,
        preempt_pending: true,
        expected_state_rev: None,
        ttl_ms: 1200,
        max_retries: 0,
        retry_interval_ms: 100,
        hold_ms: 30,
        trace_tag: Some("no-lease".into()),
    };
    write_frame(
        &mut disp_sock,
        &ClientMsg::Ext {
            client_req_id: 2,
            channel: CHANNEL_COMBAT_DISPATCH.into(),
            payload: rmp_serde::to_vec_named(&CombatDispatchRequest::Submit {
                intent: intent_no_lease,
            })
            .unwrap(),
        },
    )
    .await
    .unwrap();
    let rej_resp = recv_until(&mut disp_sock, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::ExtResp { client_req_id: 2, .. })
    })
    .await;
    match rej_resp {
        ServerMsg::ExtResp {
            ok: true, payload, ..
        } => {
            let ack: CombatDispatchAck = rmp_serde::from_slice(&payload).unwrap();
            assert!(!ack.accepted);
            assert_eq!(ack.detail.as_deref(), Some("INTERACTIVE_LEASE_REQUIRED"));
        }
        other => panic!("unexpected no-lease resp: {other:?}"),
    }

    // 3. Acquire Interactive lease -> submit KeySentOnly intent -> receive ExtEvent(combat.dispatch.receipt, KeySent)!
    write_frame(
        &mut disp_sock,
        &ClientMsg::Ext {
            client_req_id: 3,
            channel: CHANNEL_DOMAIN_SESSION.into(),
            payload: rmp_serde::to_vec_named(&DomainSessionRequest {
                op: SessionOp::AcquireInteractive,
                role: Some("combat.dispatch".into()),
                app_id: None,
                auto_stop_on_disconnect: false,
            })
            .unwrap(),
        },
    )
    .await
    .unwrap();
    let _ = recv_until(&mut disp_sock, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::ExtResp { client_req_id: 3, ok: true, .. })
    })
    .await;

    let intent_ok = CastIntent {
        intent_id: 10,
        target: ActionTarget::RawKey {
            key: "2".into(),
            modifiers: vec!["shift".into()],
        },
        timing: FireTiming::Immediate,
        ack: AckExpectation::KeySentOnly,
        cancel_guard: None,
        follow_up: None,
        preempt_pending: true,
        expected_state_rev: None,
        ttl_ms: 1500,
        max_retries: 0,
        retry_interval_ms: 100,
        hold_ms: 25,
        trace_tag: Some("e2e-ok".into()),
    };
    write_frame(
        &mut disp_sock,
        &ClientMsg::Ext {
            client_req_id: 4,
            channel: CHANNEL_COMBAT_DISPATCH.into(),
            payload: rmp_serde::to_vec_named(&CombatDispatchRequest::Submit { intent: intent_ok })
                .unwrap(),
        },
    )
    .await
    .unwrap();
    let ok_resp = recv_until(&mut disp_sock, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::ExtResp { client_req_id: 4, .. })
    })
    .await;
    match ok_resp {
        ServerMsg::ExtResp {
            ok: true, payload, ..
        } => {
            let ack: CombatDispatchAck = rmp_serde::from_slice(&payload).unwrap();
            assert!(ack.accepted);
        }
        other => panic!("unexpected submit resp: {other:?}"),
    }

    let receipt_ev = recv_until(&mut disp_sock, Duration::from_secs(3), |m| {
        matches!(m, ServerMsg::ExtEvent { channel, .. } if channel == CHANNEL_COMBAT_DISPATCH_RECEIPT)
    })
    .await;
    match receipt_ev {
        ServerMsg::ExtEvent { payload, .. } => {
            let r: DispatchReceipt = rmp_serde::from_slice(&payload).unwrap();
            assert_eq!(r.intent_id, 10);
            assert_eq!(r.outcome, DispatchOutcome::KeySent);
            assert_eq!(r.resolved_key.as_deref(), Some("shift+2"));
            assert_eq!(r.trace_tag.as_deref(), Some("e2e-ok"));
        }
        _ => unreachable!(),
    }

    // 4. Submit CastOrGcd intent (stays in AwaitingAck), then abruptly disconnect -> AbortedSafety + ReadOnly!
    let intent_hang = CastIntent {
        intent_id: 11,
        target: ActionTarget::RawKey {
            key: "3".into(),
            modifiers: vec![],
        },
        timing: FireTiming::Immediate,
        ack: AckExpectation::CastOrGcd,
        cancel_guard: None,
        follow_up: None,
        preempt_pending: true,
        expected_state_rev: None,
        ttl_ms: 5000,
        max_retries: 0,
        retry_interval_ms: 100,
        hold_ms: 25,
        trace_tag: Some("disconnect-test".into()),
    };
    write_frame(
        &mut disp_sock,
        &ClientMsg::Ext {
            client_req_id: 5,
            channel: CHANNEL_COMBAT_DISPATCH.into(),
            payload: rmp_serde::to_vec_named(&CombatDispatchRequest::Submit {
                intent: intent_hang,
            })
            .unwrap(),
        },
    )
    .await
    .unwrap();
    let _ = recv_until(&mut disp_sock, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::ExtResp { client_req_id: 5, ok: true, .. })
    })
    .await;

    // Abruptly drop dispatcher socket!
    drop(disp_sock);
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Observer verifies dispatcher aborted the orphaned intent & daemon returned to ReadOnly
    write_frame(
        &mut obs,
        &ClientMsg::Ext {
            client_req_id: 100,
            channel: CHANNEL_COMBAT_DISPATCH.into(),
            payload: rmp_serde::to_vec_named(&CombatDispatchRequest::Status).unwrap(),
        },
    )
    .await
    .unwrap();
    let st_resp = recv_until(&mut obs, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::ExtResp { client_req_id: 100, .. })
    })
    .await;
    match st_resp {
        ServerMsg::ExtResp {
            ok: true, payload, ..
        } => {
            let st: DispatcherStatus = rmp_serde::from_slice(&payload).unwrap();
            assert_eq!(st.state, "idle");
            assert!(st.total_aborted >= 1, "disconnect must count AbortedSafety");
        }
        other => panic!("unexpected status resp: {other:?}"),
    }

    write_frame(
        &mut obs,
        &ClientMsg::Ext {
            client_req_id: 101,
            channel: CHANNEL_DOMAIN_INFO.into(),
            payload: Vec::new(),
        },
    )
    .await
    .unwrap();
    let info_resp = recv_until(&mut obs, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::ExtResp { client_req_id: 101, .. })
    })
    .await;
    match info_resp {
        ServerMsg::ExtResp {
            ok: true, payload, ..
        } => {
            let info: DomainInfoResponse = rmp_serde::from_slice(&payload).unwrap();
            assert_eq!(info.uplink_mode, "readonly");
            assert_eq!(info.write_lock.interactive_refs, 0);
        }
        other => panic!("unexpected info resp: {other:?}"),
    }

    drop(obs);
    let _ = shutdown_tx.send(());
    daemon_task.await.unwrap().unwrap();
    assert!(!disc_path.exists());
}
