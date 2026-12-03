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
    DomainInfoResponse, DomainSessionRequest, DomainSessionResponse, DomainStatePayload,
    SessionOp, SubscribeRequest, SubscribeResponse, CHANNEL_DOMAIN_DELTA, CHANNEL_DOMAIN_INFO,
    CHANNEL_DOMAIN_SESSION, CHANNEL_DOMAIN_SNAPSHOT, CHANNEL_DOMAIN_SUBSCRIBE,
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
