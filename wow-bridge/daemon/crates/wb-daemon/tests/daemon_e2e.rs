use std::path::PathBuf;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;
use wb_daemon::{run_daemon, DaemonConfig, SingleInstanceLock};
use wb_ipc::{read_frame, write_frame};
use wb_proto::minipack::{self, MpValue};
use wb_tray::HeadlessTray;
use wb_types::capture::CaptureBackendKind;
use wb_types::input::UplinkMode;
use wb_types::ipc::{ClientMsg, ControlAction, DiscoveryInfo, QueryItemReq, ServerMsg};
use wb_types::proto::{CodecKind, ResponseStatus};

fn temp_discovery_path(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "wb_daemon_e2e_{}_{}_{}.json",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    p
}

async fn recv_until<F>(stream: &mut TcpStream, max_wait: Duration, mut pred: F) -> ServerMsg
where
    F: FnMut(&ServerMsg) -> bool,
{
    let deadline = tokio::time::Instant::now() + max_wait;
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!rem.is_zero(), "timed out waiting for matching ServerMsg");
        let msg: ServerMsg = timeout(rem, read_frame(stream))
            .await
            .expect("read timeout")
            .expect("read frame")
            .expect("unexpected EOF");
        if pred(&msg) {
            return msg;
        }
    }
}

#[test]
fn single_instance_lock_prevents_duplicate_daemon() {
    let disc = temp_discovery_path("lock");
    let lock1 = SingleInstanceLock::acquire_for_discovery(&disc).expect("first lock should succeed");
    assert!(
        SingleInstanceLock::acquire_for_discovery(&disc).is_err(),
        "second lock for same discovery path must fail"
    );
    drop(lock1);
    let _lock2 = SingleInstanceLock::acquire_for_discovery(&disc)
        .expect("lock should succeed after previous holder dropped");
}

#[tokio::test]
async fn full_daemon_synthetic_e2e_all_four_primitives_sack_and_click() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter("wb_daemon=debug,wb_ipc=info")
        .with_test_writer()
        .try_init();
    let disc_path = temp_discovery_path("full");
    let cfg = DaemonConfig {
        capture_kind: CaptureBackendKind::Synthetic,
        ipc_port: 0,
        discovery_path: Some(disc_path.clone()),
        uplink_mode: UplinkMode::ReadOnly,
        no_tray: true,
        no_lock: false,
        target_fps: 120,
        log_level: "warn".into(),
        synthetic_drop_chunk: true,
        ..DaemonConfig::default()
    };

    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let (ready_tx, ready_rx) = oneshot::channel();
    let daemon_task = tokio::spawn(async move {
        run_daemon(cfg, Box::new(HeadlessTray), None, shutdown_rx, Some(ready_tx)).await
    });

    let started = timeout(Duration::from_secs(5), ready_rx)
        .await
        .expect("daemon start timeout")
        .expect("daemon ready channel");

    // 1. Read daemon.json written atomically by wb-ipc.
    let disc_raw = std::fs::read_to_string(&started.discovery_path).expect("read daemon.json");
    let disc: DiscoveryInfo = serde_json::from_str(&disc_raw).expect("parse daemon.json");
    assert_eq!(disc.endpoint, started.endpoint);
    assert_eq!(disc.token, started.token);

    // 2. Connect TCP client, authenticate with 128-bit token, subscribe to everything.
    let mut sock = TcpStream::connect(&disc.endpoint)
        .await
        .expect("connect daemon");
    sock.set_nodelay(true).unwrap();

    write_frame(
        &mut sock,
        &ClientMsg::Hello {
            token: disc.token.clone(),
            client_name: "rust-e2e".into(),
            sdk_version: "0.1.0".into(),
            defer_initial_replay: false,
        },
    )
    .await
    .unwrap();
    let ack: ServerMsg = read_frame(&mut sock).await.unwrap().expect("ack frame");
    assert!(matches!(ack, ServerMsg::HelloAck { ok: true, .. }));

    write_frame(
        &mut sock,
        &ClientMsg::Subscribe {
            namespaces: Vec::new(),
            include_state: true,
            include_events: true,
            include_streams: true,
            include_aux_roi: true,
            include_glyph: true,
            include_status: true,
        },
    )
    .await
    .unwrap();

    // 3. Verify Manifest, StateFrame, Event, Stream, and AuxRoi all arrive from optical Display P3 frames.
    let mut saw_manifest = false;
    let mut saw_state = false;
    let mut saw_event = false;
    let mut saw_stream = false;
    let mut saw_aux = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !(saw_manifest && saw_state && saw_event && saw_stream && saw_aux) {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !rem.is_zero(),
            "missing optical streams: manifest={saw_manifest} state={saw_state} event={saw_event} stream={saw_stream} aux={saw_aux}"
        );
        let msg: ServerMsg = timeout(rem, read_frame(&mut sock))
            .await
            .expect("optical read timeout")
            .expect("optical frame")
            .expect("unexpected EOF");
        match msg {
            ServerMsg::Manifest { apps, .. } if apps.iter().any(|a| a.ns == "demo") => {
                saw_manifest = true;
            }
            ServerMsg::StateFrame { slots, .. }
                if slots.iter().any(|s| s.ns == "demo" && s.name == "player") =>
            {
                let slot = slots.iter().find(|s| s.name == "player").unwrap();
                let val = minipack::decode(&slot.payload).unwrap();
                assert_eq!(val.map_get("hp").and_then(MpValue::as_u64), Some(100));
                saw_state = true;
            }
            ServerMsg::Event {
                ns, name, lost, ..
            } if ns == "demo" && name == "loot" => {
                assert_eq!(lost, 0);
                saw_event = true;
            }
            ServerMsg::Stream { ns, name, .. } if ns == "demo" && name == "ah.snapshot" => {
                saw_stream = true;
            }
            ServerMsg::AuxRoi {
                width, height, rgb, ..
            } if width == 16 && height == 8 && rgb.len() == 16 * 8 * 3 => {
                saw_aux = true;
            }
            _ => {}
        }
    }

    // 4. Safety Gate: Query in default ReadOnly mode MUST be rejected with UplinkDisabled.
    write_frame(
        &mut sock,
        &ClientMsg::Query {
            client_req_id: 100,
            items: vec![QueryItemReq {
                ns: "demo".into(),
                method: "bag.free".into(),
                params: Vec::new(),
                codec: CodecKind::MiniPack,
            }],
            idle_timeout_ms: 2000,
            max_retries: 1,
            retry_on_chunk_loss: true,
            max_sack_rounds: 0,
        },
    )
    .await
    .unwrap();
    let ro_resp = recv_until(&mut sock, Duration::from_secs(3), |m| {
        matches!(m, ServerMsg::QueryResult { client_req_id: 100, .. })
    })
    .await;
    if let ServerMsg::QueryResult { results, .. } = ro_resp {
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].status, ResponseStatus::UplinkDisabled);
    }

    // 5. Switch daemon to Interactive mode via IPC Control.
    write_frame(
        &mut sock,
        &ClientMsg::Control {
            action: ControlAction::SetInteractive,
        },
    )
    .await
    .unwrap();
    let _ = recv_until(&mut sock, Duration::from_secs(3), |m| {
        matches!(
            m,
            ServerMsg::Status(s) if s.uplink_mode == UplinkMode::Interactive
        )
    })
    .await;

    // 6. Batched Query (`demo:bag.free` + `demo:ping`) over real optical loop.
    let ping_params = minipack::encode(&MpValue::Str("hi-wb9".into()), true);
    write_frame(
        &mut sock,
        &ClientMsg::Query {
            client_req_id: 101,
            items: vec![
                QueryItemReq {
                    ns: "demo".into(),
                    method: "bag.free".into(),
                    params: Vec::new(),
                    codec: CodecKind::MiniPack,
                },
                QueryItemReq {
                    ns: "demo".into(),
                    method: "ping".into(),
                    params: ping_params,
                    codec: CodecKind::MiniPack,
                },
            ],
            idle_timeout_ms: 3000,
            max_retries: 2,
            retry_on_chunk_loss: true,
            max_sack_rounds: 0,
        },
    )
    .await
    .unwrap();
    let q_resp = recv_until(&mut sock, Duration::from_secs(4), |m| {
        matches!(m, ServerMsg::QueryResult { client_req_id: 101, .. })
    })
    .await;
    if let ServerMsg::QueryResult { results, .. } = q_resp {
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].status, ResponseStatus::Ok);
        let bag = minipack::decode(&results[0].payload).unwrap();
        assert_eq!(bag.map_get("free").and_then(MpValue::as_u64), Some(42));
        assert_eq!(results[1].status, ResponseStatus::Ok);
        let ping = minipack::decode(&results[1].payload).unwrap();
        assert_eq!(ping.map_get("echo").and_then(MpValue::as_str), Some("hi-wb9"));
    }

    // 7a. Default `max_sack_rounds: 0` MUST NOT send `/wb9 r` even when chunk 1 is dropped!
    write_frame(
        &mut sock,
        &ClientMsg::Query {
            client_req_id: 1015,
            items: vec![QueryItemReq {
                ns: "demo".into(),
                method: "large".into(),
                params: Vec::new(),
                codec: CodecKind::MiniPack,
            }],
            idle_timeout_ms: 700,
            max_retries: 0,
            retry_on_chunk_loss: false,
            max_sack_rounds: 0,
        },
    )
    .await
    .unwrap();
    let no_sack_resp = recv_until(&mut sock, Duration::from_secs(3), |m| {
        matches!(m, ServerMsg::QueryResult { client_req_id: 1015, .. })
    })
    .await;
    if let ServerMsg::QueryResult { results, .. } = no_sack_resp {
        assert_eq!(results[0].status, ResponseStatus::TimeoutUncertain);
    }
    let st_before_sack = recv_until(&mut sock, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::Status(_))
    })
    .await;
    if let ServerMsg::Status(s) = st_before_sack {
        assert_eq!(
            s.metrics.sack_retransmits, 0,
            "SACK must stay disabled when max_sack_rounds == 0"
        );
    }

    // 7b. Opt-in SACK (`max_sack_rounds: 2`) recovers intentionally dropped chunk via `/wb9 r`!
    let drop_params = minipack::encode(
        &MpValue::Map(vec![(MpValue::Str("drop".into()), MpValue::Bool(true))]),
        true,
    );
    write_frame(
        &mut sock,
        &ClientMsg::Query {
            client_req_id: 102,
            items: vec![QueryItemReq {
                ns: "demo".into(),
                method: "large".into(),
                params: drop_params,
                codec: CodecKind::MiniPack,
            }],
            idle_timeout_ms: 5000,
            max_retries: 0,
            retry_on_chunk_loss: false,
            max_sack_rounds: 2,
        },
    )
    .await
    .unwrap();
    let mut saw_progress = false;
    let large_resp = recv_until(&mut sock, Duration::from_secs(6), |m| match m {
        ServerMsg::CallProgress {
            client_req_id: 102,
            received_chunks,
            total_chunks,
        } => {
            if *received_chunks > 0 && *total_chunks > 1 {
                saw_progress = true;
            }
            false
        }
        ServerMsg::QueryResult {
            client_req_id: 102, ..
        } => true,
        _ => false,
    })
    .await;
    assert!(saw_progress, "expected CallProgress before SACK completion");
    if let ServerMsg::QueryResult { results, .. } = large_resp {
        assert_eq!(results[0].status, ResponseStatus::Ok);
        let val = minipack::decode(&results[0].payload).unwrap();
        let data_str = val.map_get("data").and_then(MpValue::as_str).unwrap();
        assert!(data_str.len() > 2000);
        assert!(data_str.starts_with("WOW_BRIDGE_LARGE_PAYLOAD_CHUNK_SACK_OK_"));
    }

    // 8. Two-stage Hardware Click Call (`demo:trade.accept`).
    write_frame(
        &mut sock,
        &ClientMsg::Call {
            client_req_id: 103,
            ns: "demo".into(),
            method: "trade.accept".into(),
            params: Vec::new(),
            codec: CodecKind::MiniPack,
            allow_hardware_click: true,
            streaming: false,
            idle_timeout_ms: 5000,
            max_sack_rounds: 0,
        },
    )
    .await
    .unwrap();
    let click_resp = recv_until(&mut sock, Duration::from_secs(4), |m| {
        matches!(m, ServerMsg::CallResult { client_req_id: 103, .. })
    })
    .await;
    if let ServerMsg::CallResult {
        status, payload, ..
    } = click_resp
    {
        assert_eq!(status, ResponseStatus::Ok);
        let val = minipack::decode(&payload).unwrap();
        assert_eq!(val.map_get("accepted"), Some(&MpValue::Bool(true)));
        assert_eq!(val.map_get("clicked"), Some(&MpValue::Bool(true)));
    }

    // 9. Server-Streaming Call (`demo:ah.scan`, 3 batches).
    write_frame(
        &mut sock,
        &ClientMsg::Call {
            client_req_id: 104,
            ns: "demo".into(),
            method: "ah.scan".into(),
            params: Vec::new(),
            codec: CodecKind::MiniPack,
            allow_hardware_click: false,
            streaming: true,
            idle_timeout_ms: 5000,
            max_sack_rounds: 0,
        },
    )
    .await
    .unwrap();
    let mut batches = Vec::new();
    let _final = recv_until(&mut sock, Duration::from_secs(4), |m| {
        if let ServerMsg::CallStreamChunk {
            client_req_id: 104,
            batch_seq,
            is_final,
            payload,
            ..
        } = m
        {
            let val = minipack::decode(payload).unwrap();
            batches.push((*batch_seq, *is_final, val.map_get("batch").and_then(MpValue::as_u64)));
            *is_final
        } else {
            false
        }
    })
    .await;
    assert_eq!(
        batches,
        vec![(0, false, Some(0)), (1, false, Some(1)), (2, true, Some(2))]
    );

    // 10. Vanilla daemon (no extension) returns NO_EXTENSION for ClientMsg::Ext instead of hanging.
    write_frame(
        &mut sock,
        &ClientMsg::Ext {
            client_req_id: 9001,
            channel: "ext.test".into(),
            payload: vec![],
        },
    )
    .await
    .unwrap();
    let no_ext = recv_until(&mut sock, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::ExtResp { client_req_id: 9001, .. })
    })
    .await;
    assert!(matches!(
        no_ext,
        ServerMsg::ExtResp {
            client_req_id: 9001,
            ok: false,
            error_code: Some(ref code),
            ..
        } if code == "NO_EXTENSION"
    ));

    // 11. Graceful shutdown removes daemon.json cleanly.
    let _ = shutdown_tx.send(());
    daemon_task
        .await
        .expect("daemon join")
        .expect("daemon exited cleanly");
    assert!(
        !disc_path.exists(),
        "daemon.json must be removed on graceful shutdown"
    );
}

#[tokio::test]
async fn daemon_extension_in_process_tap_local_rpc_and_lifecycle_e2e() {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use wb_daemon::{
        run_daemon_with_extension, DaemonExtension, ExtensionAction, ExtensionContext,
    };
    use wb_types::ipc::ClientLifecycleEvent;

    #[derive(Default)]
    struct SharedStats {
        saw_manifest: bool,
        saw_state: bool,
        saw_event: bool,
        saw_status: bool,
        tick_count: u64,
        connected_ids: Vec<u64>,
        disconnected_ids: Vec<u64>,
        mode_changes: Vec<UplinkMode>,
    }

    struct MockExt {
        stats: Arc<Mutex<SharedStats>>,
        next_local_req_id: u64,
        pending_local: HashMap<u64, (u64, u64)>, // local_req_id -> (client_id, client_req_id)
        subscribers: Vec<u64>,
        rev: u64,
    }

    impl DaemonExtension for MockExt {
        fn name(&self) -> &'static str {
            "mock-ext"
        }

        fn on_server_msg(&mut self, msg: &ServerMsg, ctx: &mut ExtensionContext<'_>) {
            let mut st = self.stats.lock().unwrap();
            match msg {
                ServerMsg::Manifest { .. } => st.saw_manifest = true,
                ServerMsg::StateFrame { fast_seq, .. } => {
                    st.saw_state = true;
                    drop(st);
                    self.rev += 1;
                    for &cid in &self.subscribers {
                        ctx.emit(ExtensionAction::SendExtEvent {
                            client_id: cid,
                            channel: "mock.state_tap".into(),
                            rev: self.rev,
                            payload: fast_seq.to_le_bytes().to_vec(),
                        });
                    }
                    return;
                }
                ServerMsg::Event { .. } => st.saw_event = true,
                ServerMsg::Status(_) => st.saw_status = true,
                _ => {}
            }
        }

        fn on_ext_request(
            &mut self,
            client_id: u64,
            client_req_id: u64,
            channel: &str,
            payload: &[u8],
            ctx: &mut ExtensionContext<'_>,
        ) {
            match channel {
                "mock.subscribe" => {
                    if !self.subscribers.contains(&client_id) {
                        self.subscribers.push(client_id);
                    }
                    ctx.emit(ExtensionAction::SendExtResp {
                        client_id,
                        client_req_id,
                        ok: true,
                        error_code: None,
                        error: None,
                        payload: b"subscribed".to_vec(),
                    });
                }
                "mock.local_query" => {
                    // Proxy through LOCAL_EXTENSION_CLIENT_ID = 0 without TCP!
                    self.next_local_req_id += 1;
                    let lid = self.next_local_req_id;
                    self.pending_local.insert(lid, (client_id, client_req_id));
                    if ctx.uplink_mode == UplinkMode::ReadOnly {
                        ctx.emit(ExtensionAction::LocalControl {
                            action: ControlAction::SetInteractive,
                        });
                    }
                    ctx.emit(ExtensionAction::LocalQuery {
                        local_req_id: lid,
                        items: vec![QueryItemReq {
                            ns: "demo".into(),
                            method: "ping".into(),
                            params: minipack::encode(&MpValue::Str("from-ext".into()), true),
                            codec: CodecKind::MiniPack,
                        }],
                        idle_timeout_ms: 3000,
                        max_retries: 2,
                        retry_on_chunk_loss: true,
                        max_sack_rounds: 0,
                    });
                }
                "mock.echo" => {
                    ctx.emit(ExtensionAction::SendExtResp {
                        client_id,
                        client_req_id,
                        ok: true,
                        error_code: None,
                        error: None,
                        payload: payload.to_vec(),
                    });
                }
                _ => {
                    ctx.emit(ExtensionAction::SendExtResp {
                        client_id,
                        client_req_id,
                        ok: false,
                        error_code: Some("UNKNOWN_CHANNEL".into()),
                        error: Some(format!("unknown channel: {channel}")),
                        payload: Vec::new(),
                    });
                }
            }
        }

        fn on_local_rpc_msg(&mut self, msg: ServerMsg, ctx: &mut ExtensionContext<'_>) {
            if let ServerMsg::QueryResult {
                client_req_id: lid,
                results,
                ..
            } = msg
            {
                if let Some((cid, creq)) = self.pending_local.remove(&lid) {
                    let ok = results
                        .first()
                        .map(|r| r.status == ResponseStatus::Ok)
                        .unwrap_or(false);
                    let payload = results
                        .into_iter()
                        .next()
                        .map(|r| r.payload)
                        .unwrap_or_default();
                    ctx.emit(ExtensionAction::SendExtResp {
                        client_id: cid,
                        client_req_id: creq,
                        ok,
                        error_code: None,
                        error: None,
                        payload,
                    });
                    // Restore ReadOnly automatically after local RPC finishes.
                    ctx.emit(ExtensionAction::LocalControl {
                        action: ControlAction::SetReadonly,
                    });
                }
            }
        }

        fn on_client_lifecycle(
            &mut self,
            ev: ClientLifecycleEvent,
            _ctx: &mut ExtensionContext<'_>,
        ) {
            let mut st = self.stats.lock().unwrap();
            match ev {
                ClientLifecycleEvent::Connected { client_id, .. } => {
                    st.connected_ids.push(client_id);
                }
                ClientLifecycleEvent::Disconnected { client_id } => {
                    st.disconnected_ids.push(client_id);
                    self.subscribers.retain(|&id| id != client_id);
                }
            }
        }

        fn on_uplink_mode_changed(&mut self, mode: UplinkMode, _ctx: &mut ExtensionContext<'_>) {
            self.stats.lock().unwrap().mode_changes.push(mode);
        }

        fn on_tick(&mut self, _ctx: &mut ExtensionContext<'_>) {
            self.stats.lock().unwrap().tick_count += 1;
        }
    }

    let stats = Arc::new(Mutex::new(SharedStats::default()));
    let ext = MockExt {
        stats: Arc::clone(&stats),
        next_local_req_id: 0,
        pending_local: HashMap::new(),
        subscribers: Vec::new(),
        rev: 0,
    };

    let disc_path = temp_discovery_path("ext_e2e");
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
            Some(Box::new(ext)),
        )
        .await
    });

    let started = timeout(Duration::from_secs(5), ready_rx)
        .await
        .expect("daemon start timeout")
        .expect("daemon ready channel");

    // Connect with defer_initial_replay=true (pure high-level client).
    let mut sock = TcpStream::connect(&started.endpoint)
        .await
        .expect("connect daemon");
    sock.set_nodelay(true).unwrap();

    write_frame(
        &mut sock,
        &ClientMsg::Hello {
            token: started.token.clone(),
            client_name: "ext-e2e".into(),
            sdk_version: "0.1.0".into(),
            defer_initial_replay: true,
        },
    )
    .await
    .unwrap();
    let ack: ServerMsg = read_frame(&mut sock).await.unwrap().expect("ack");
    assert!(matches!(ack, ServerMsg::HelloAck { ok: true, .. }));

    // 1. Echo over Ext
    write_frame(
        &mut sock,
        &ClientMsg::Ext {
            client_req_id: 1,
            channel: "mock.echo".into(),
            payload: b"hello-ext".to_vec(),
        },
    )
    .await
    .unwrap();
    let echo_resp = recv_until(&mut sock, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::ExtResp { client_req_id: 1, .. })
    })
    .await;
    assert_eq!(
        echo_resp,
        ServerMsg::ExtResp {
            client_req_id: 1,
            ok: true,
            error_code: None,
            error: None,
            payload: b"hello-ext".to_vec(),
        }
    );

    // 2. Subscribe to extension tap and receive pushed ExtEvent driven by in-process StateFrame tap.
    write_frame(
        &mut sock,
        &ClientMsg::Ext {
            client_req_id: 2,
            channel: "mock.subscribe".into(),
            payload: vec![],
        },
    )
    .await
    .unwrap();
    let _ = recv_until(&mut sock, Duration::from_secs(2), |m| {
        matches!(m, ServerMsg::ExtResp { client_req_id: 2, ok: true, .. })
    })
    .await;
    let tap_ev = recv_until(&mut sock, Duration::from_secs(3), |m| {
        matches!(m, ServerMsg::ExtEvent { channel, .. } if channel == "mock.state_tap")
    })
    .await;
    assert!(matches!(tap_ev, ServerMsg::ExtEvent { rev, .. } if rev >= 1));

    // 3. Trigger in-process LocalControl(SetInteractive) + LocalQuery(demo:ping) -> on_local_rpc_msg -> ExtResp!
    write_frame(
        &mut sock,
        &ClientMsg::Ext {
            client_req_id: 3,
            channel: "mock.local_query".into(),
            payload: vec![],
        },
    )
    .await
    .unwrap();
    let local_q_resp = recv_until(&mut sock, Duration::from_secs(5), |m| {
        matches!(m, ServerMsg::ExtResp { client_req_id: 3, .. })
    })
    .await;
    match local_q_resp {
        ServerMsg::ExtResp {
            ok, payload, ..
        } => {
            assert!(ok, "local query through extension should succeed");
            let val = minipack::decode(&payload).expect("decode minipack");
            assert_eq!(
                val.map_get("echo").and_then(MpValue::as_str),
                Some("from-ext")
            );
        }
        other => panic!("unexpected resp: {other:?}"),
    }

    // 4. External Control mode change must trigger on_uplink_mode_changed.
    write_frame(
        &mut sock,
        &ClientMsg::Control {
            action: ControlAction::SetInteractive,
        },
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    // 5. Disconnect socket abruptly and verify extension receives Disconnected.
    drop(sock);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if !stats.lock().unwrap().disconnected_ids.is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "extension never received Disconnected lifecycle event"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    {
        let st = stats.lock().unwrap();
        assert!(st.saw_manifest, "extension should have tapped Manifest");
        assert!(st.saw_state, "extension should have tapped StateFrame");
        assert!(st.saw_event, "extension should have tapped Event");
        assert!(st.saw_status, "extension should have tapped Status");
        assert!(st.tick_count > 0, "extension on_tick should have run");
        assert_eq!(st.connected_ids.len(), 1);
        assert_eq!(st.disconnected_ids, st.connected_ids);
        assert!(
            st.mode_changes.contains(&UplinkMode::Interactive),
            "extension should observe external Control mode changes"
        );
    }

    let _ = shutdown_tx.send(());
    daemon_task
        .await
        .expect("daemon join")
        .expect("daemon clean exit");
}
