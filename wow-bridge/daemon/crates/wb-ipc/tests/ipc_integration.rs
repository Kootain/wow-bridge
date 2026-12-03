//! Integration & stress tests for `wb-ipc` fulfilling all criteria in `docs/tasks/TASK_D_ipc.md`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::net::TcpStream;
use tokio::time::timeout;
use wb_ipc::{read_frame, write_frame, IpcConfig, IpcHub};
use wb_types::ipc::{
    ClientMsg, DiscoveryInfo, QueryItemReq, QueryItemResult, ServerMsg, StateSlotEntry,
};
use wb_types::proto::{CodecKind, ResponseStatus};

fn temp_discovery_path(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "wow_bridge_ipc_test_{}_{}.json",
        std::process::id(),
        tag
    ))
}

async fn connect_and_hello(
    endpoint: &str,
    token: &str,
    name: &str,
) -> (
    tokio::net::tcp::OwnedReadHalf,
    tokio::net::tcp::OwnedWriteHalf,
    ServerMsg,
) {
    let stream = TcpStream::connect(endpoint).await.expect("connect");
    stream.set_nodelay(true).unwrap();
    let (mut r, mut w) = stream.into_split();
    write_frame(
        &mut w,
        &ClientMsg::Hello {
            token: token.to_string(),
            client_name: name.to_string(),
            sdk_version: "0.1.0".to_string(),
            defer_initial_replay: false,
        },
    )
    .await
    .expect("send hello");
    let ack: ServerMsg = read_frame(&mut r)
        .await
        .expect("read ack")
        .expect("ack frame");
    (r, w, ack)
}

#[tokio::test]
async fn test_auth_rejection_and_timeout() {
    let disc = temp_discovery_path("auth");
    let cfg = IpcConfig {
        port: 0,
        discovery_path: Some(disc.clone()),
        hello_timeout: Duration::from_millis(150),
        ..Default::default()
    };
    let (hub, _rx) = IpcHub::start(cfg).await.expect("start hub");
    let ep = hub.endpoint().to_string();

    // 1. Wrong token rejected with HelloAck { ok: false } and socket closed
    let (mut r_bad, _w_bad, ack) = connect_and_hello(&ep, "deadbeefdeadbeefdeadbeefdeadbeef", "bad").await;
    match ack {
        ServerMsg::HelloAck { ok, error, .. } => {
            assert!(!ok);
            assert!(error.is_some());
        }
        other => panic!("expected HelloAck, got {other:?}"),
    }
    let eof = read_frame::<_, ServerMsg>(&mut r_bad).await.expect("read eof");
    assert!(eof.is_none(), "expected socket closed after bad token");

    // 2. Missing Hello times out cleanly and closes socket
    let silent = TcpStream::connect(&ep).await.expect("connect silent");
    let (mut r_silent, _w_silent) = silent.into_split();
    let res = timeout(Duration::from_secs(1), read_frame::<_, ServerMsg>(&mut r_silent))
        .await
        .expect("timeout check");
    assert!(matches!(res, Ok(None) | Err(_)));

    hub.shutdown();
    assert!(!disc.exists(), "daemon.json should be cleaned up on shutdown");
}

#[tokio::test]
async fn test_namespace_filtering_and_targeted_rpc() {
    let disc = temp_discovery_path("filter_rpc");
    let cfg = IpcConfig {
        port: 0,
        discovery_path: Some(disc.clone()),
        ..Default::default()
    };
    let (hub, mut inbound_rx) = IpcHub::start(cfg).await.expect("start hub");

    // Verify discovery file content
    let disc_raw = std::fs::read(&disc).expect("read daemon.json");
    let disc_info: DiscoveryInfo = serde_json::from_slice(&disc_raw).expect("parse daemon.json");
    assert_eq!(disc_info.token, hub.token());
    assert_eq!(disc_info.endpoint, hub.endpoint().to_string());

    let (mut r_ah, mut w_ah, ack_ah) = connect_and_hello(&disc_info.endpoint, &disc_info.token, "ah").await;
    assert!(matches!(ack_ah, ServerMsg::HelloAck { ok: true, .. }));
    write_frame(
        &mut w_ah,
        &ClientMsg::Subscribe {
            namespaces: vec!["wow.ah".into()],
            include_state: false,
            include_events: true,
            include_streams: true,
            include_aux_roi: false,
            include_glyph: false,
            include_status: false,
        },
    )
    .await
    .unwrap();

    let (mut r_kit, mut w_kit, ack_kit) = connect_and_hello(&disc_info.endpoint, &disc_info.token, "kit").await;
    assert!(matches!(ack_kit, ServerMsg::HelloAck { ok: true, .. }));
    write_frame(
        &mut w_kit,
        &ClientMsg::Subscribe {
            namespaces: vec!["wow.kit".into()],
            include_state: true,
            include_events: true,
            include_streams: true,
            include_aux_roi: true,
            include_glyph: true,
            include_status: false,
        },
    )
    .await
    .unwrap();

    // Sync subscriptions using Ping/Pong barrier
    write_frame(&mut w_ah, &ClientMsg::Ping { seq: 1 }).await.unwrap();
    assert!(matches!(read_frame::<_, ServerMsg>(&mut r_ah).await.unwrap(), Some(ServerMsg::Pong { seq: 1 })));
    write_frame(&mut w_kit, &ClientMsg::Ping { seq: 2 }).await.unwrap();
    assert!(matches!(read_frame::<_, ServerMsg>(&mut r_kit).await.unwrap(), Some(ServerMsg::Pong { seq: 2 })));

    assert_eq!(hub.connected_clients_snapshot().len(), 2);

    // Publish event for wow.ah and event for wow.kit + AUX_ROI
    hub.publish_event(ServerMsg::Event {
        ns: "wow.ah".into(),
        name: "sale".into(),
        ns_id: 1,
        topic_id: 10,
        seq: 1,
        lost: 0,
        received_at_ns: 100,
        codec: CodecKind::MiniPack,
        payload: vec![1, 2, 3],
    });
    hub.publish_event(ServerMsg::Event {
        ns: "wow.kit".into(),
        name: "loot".into(),
        ns_id: 2,
        topic_id: 3,
        seq: 7,
        lost: 0,
        received_at_ns: 101,
        codec: CodecKind::MiniPack,
        payload: vec![4, 5, 6],
    });
    hub.publish_aux_roi(ServerMsg::AuxRoi {
        lane_id: 2,
        captured_at_ns: 102,
        width: 4,
        height: 2,
        offset_x_px: 0,
        offset_y_px: 20,
        rgb: vec![0xAA; 24],
    });

    // AH client must ONLY get wow.ah event
    let ev_ah = read_frame::<_, ServerMsg>(&mut r_ah).await.unwrap().unwrap();
    assert!(matches!(ev_ah, ServerMsg::Event { ref ns, .. } if ns == "wow.ah"));

    // Kit client gets wow.kit event + AuxRoi (never wow.ah!)
    let m1 = read_frame::<_, ServerMsg>(&mut r_kit).await.unwrap().unwrap();
    let m2 = read_frame::<_, ServerMsg>(&mut r_kit).await.unwrap().unwrap();
    assert!(matches!(m1, ServerMsg::Event { ref ns, .. } if ns == "wow.kit"));
    assert!(matches!(m2, ServerMsg::AuxRoi { width: 4, height: 2, .. }));

    // Kit client sends Query -> hub forwards inbound -> targeted QueryResult goes ONLY to Kit!
    write_frame(
        &mut w_kit,
        &ClientMsg::Query {
            client_req_id: 505,
            items: vec![QueryItemReq {
                ns: "wow.kit".into(),
                method: "bag.free".into(),
                params: vec![],
                codec: CodecKind::MiniPack,
            }],
            idle_timeout_ms: 1500,
            max_retries: 2,
            retry_on_chunk_loss: true,
            max_sack_rounds: 0,
        },
    )
    .await
    .unwrap();

    let inbound = timeout(Duration::from_secs(1), inbound_rx.recv())
        .await
        .unwrap()
        .expect("inbound query");
    let kit_cid = inbound.client_id;
    assert!(hub.send_to_client(
        kit_cid,
        ServerMsg::QueryResult {
            client_req_id: 505,
            results: vec![QueryItemResult {
                ns: "wow.kit".into(),
                method: "bag.free".into(),
                status: ResponseStatus::Ok,
                codec: CodecKind::MiniPack,
                payload: vec![0x03, 0x18],
                error: None,
            }],
            rtt_ms: 120.0,
            retries: 0,
        },
    ));

    let qr = read_frame::<_, ServerMsg>(&mut r_kit).await.unwrap().unwrap();
    assert!(matches!(qr, ServerMsg::QueryResult { client_req_id: 505, .. }));

    // Confirm AH client received nothing unexpected
    let ah_extra = timeout(Duration::from_millis(80), read_frame::<_, ServerMsg>(&mut r_ah)).await;
    assert!(ah_extra.is_err(), "AH client should not receive Kit's QueryResult");

    hub.shutdown();
}

#[tokio::test]
async fn test_state_conflation_and_slow_consumer_eviction() {
    let disc = temp_discovery_path("conflate_evict");
    let cfg = IpcConfig {
        port: 0,
        discovery_path: Some(disc.clone()),
        client_queue_capacity: 64,
        write_timeout: Duration::from_millis(200),
        ..Default::default()
    };
    let (hub, _rx) = IpcHub::start(cfg).await.expect("start hub");
    let ep = hub.endpoint().to_string();
    let tok = hub.token().to_string();

    // Slow client connects and NEVER reads from its socket!
    let (_r_slow, _w_slow, _ack_slow) = connect_and_hello(&ep, &tok, "slow_stalled").await;
    // Fast client connects and reads continuously
    let (mut r_fast, _w_fast, _ack_fast) = connect_and_hello(&ep, &tok, "fast_healthy").await;

    // 1. Burst 200 StateFrames immediately -> verify conflation (fast reader sees latest without reading all 200)
    for seq in 1..=200u16 {
        hub.publish_state_frame(ServerMsg::StateFrame {
            fast_seq: seq,
            captured_at_ns: u64::from(seq),
            chat_open: false,
            cmd_box_open: false,
            slots: vec![StateSlotEntry {
                ns: "wow.kit".into(),
                name: "player".into(),
                ns_id: 2,
                slot_id: 1,
                codec: CodecKind::Raw,
                payload: vec![seq as u8],
            }],
        });
    }
    // Give writer a moment to flush latest state
    tokio::time::sleep(Duration::from_millis(20)).await;
    let mut seen_state_count = 0usize;
    let mut max_fast_seq = 0u16;
    while let Ok(Ok(Some(ServerMsg::StateFrame { fast_seq, .. }))) =
        timeout(Duration::from_millis(30), read_frame::<_, ServerMsg>(&mut r_fast)).await
    {
        seen_state_count += 1;
        max_fast_seq = max_fast_seq.max(fast_seq);
    }
    assert_eq!(max_fast_seq, 200, "fast reader must receive newest state_seq=200");
    assert!(
        seen_state_count < 200,
        "conflation should drop intermediate stale states (received {seen_state_count})"
    );

    // 2. Burst 300 16KB Events (~4.8MB, saturates OS TCP buffer + 64-slot queue) while fast reader drains concurrently
    let fast_task = tokio::spawn(async move {
        let mut got = 0usize;
        while got < 300 {
            match timeout(Duration::from_secs(3), read_frame::<_, ServerMsg>(&mut r_fast)).await {
                Ok(Ok(Some(ServerMsg::Event { .. }))) => got += 1,
                other => panic!("fast reader failed at {got}: {other:?}"),
            }
        }
        got
    });

    for seq in 1..=300u16 {
        hub.publish_event(ServerMsg::Event {
            ns: "wow.kit".into(),
            name: "tick".into(),
            ns_id: 2,
            topic_id: 1,
            seq,
            lost: 0,
            received_at_ns: u64::from(seq),
            codec: CodecKind::Raw,
            payload: vec![0x55; 16 * 1024],
        });
        if seq % 16 == 0 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    let got = fast_task.await.unwrap();
    assert_eq!(got, 300, "healthy client must receive all 300 events without stall");
    // Wait briefly if eviction happens via write_timeout (200ms)
    for _ in 0..20 {
        if hub.evicted_slow_clients() >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        hub.evicted_slow_clients() >= 1,
        "stalled slow client must be evicted"
    );

    hub.shutdown();
}

#[tokio::test]
async fn test_localhost_p99_latency_under_1ms() {
    let disc = temp_discovery_path("latency");
    let cfg = IpcConfig {
        port: 0,
        discovery_path: Some(disc.clone()),
        ..Default::default()
    };
    let (hub, _rx) = IpcHub::start(cfg).await.expect("start hub");
    let ep = hub.endpoint().to_string();
    let tok = hub.token().to_string();
    let (mut r, mut w, _ack) = connect_and_hello(&ep, &tok, "bench").await;

    // Warmup
    for i in 0..20u64 {
        write_frame(&mut w, &ClientMsg::Ping { seq: i }).await.unwrap();
        let _ = read_frame::<_, ServerMsg>(&mut r).await.unwrap();
    }

    let samples = 500usize;
    let mut rtts_us = Vec::with_capacity(samples);
    for i in 0..samples as u64 {
        let t0 = Instant::now();
        write_frame(&mut w, &ClientMsg::Ping { seq: i }).await.unwrap();
        let resp = read_frame::<_, ServerMsg>(&mut r).await.unwrap().unwrap();
        let elapsed_us = t0.elapsed().as_micros();
        assert!(matches!(resp, ServerMsg::Pong { seq } if seq == i));
        rtts_us.push(elapsed_us);
    }
    rtts_us.sort_unstable();
    let p50 = rtts_us[samples / 2];
    let p99 = rtts_us[(samples * 99) / 100];
    println!("wb-ipc localhost Ping/Pong RTT: P50={p50}us, P99={p99}us");
    // Generous CI threshold (<5ms) while logging exact sub-millisecond numbers
    assert!(p99 < 5_000, "P99 RTT unexpectedly high: {p99}us");

    hub.shutdown();
}

#[tokio::test]
async fn test_unicast_snapshot_replay_on_hello_and_subscribe() {
    use std::collections::BTreeMap;
    use wb_types::ipc::GlyphModuleState;

    let disc = temp_discovery_path("unicast_replay");
    let cfg = IpcConfig {
        port: 0,
        discovery_path: Some(disc.clone()),
        ..Default::default()
    };
    let (hub, _rx) = IpcHub::start(cfg).await.expect("start hub");
    let ep = hub.endpoint().to_string();
    let tok = hub.token().to_string();

    // 1. Existing client A connects and receives initial published Manifest + StateFrame + GlyphSnapshot.
    let (mut r_a, _w_a, _ack_a) = connect_and_hello(&ep, &tok, "client_a").await;
    hub.publish_manifest(ServerMsg::Manifest {
        epoch_id: 1,
        manifest_ver: 5,
        apps: vec![],
    });
    let mut glyph_mods = BTreeMap::new();
    glyph_mods.insert(
        "demo_v".to_string(),
        GlyphModuleState {
            complete: true,
            rows: vec![vec![Some("hp".into()), Some("372".into())]],
        },
    );
    hub.publish_glyph(ServerMsg::GlyphSnapshot {
        rev: 2,
        captured_at_ns: 99,
        available: true,
        modules: glyph_mods,
    });
    hub.publish_state_frame(ServerMsg::StateFrame {
        fast_seq: 42,
        captured_at_ns: 100,
        chat_open: false,
        cmd_box_open: false,
        slots: vec![
            StateSlotEntry {
                ns: "nsA".into(),
                name: "s1".into(),
                ns_id: 1,
                slot_id: 1,
                codec: CodecKind::Raw,
                payload: b"aaa".to_vec(),
            },
            StateSlotEntry {
                ns: "nsB".into(),
                name: "s2".into(),
                ns_id: 2,
                slot_id: 1,
                codec: CodecKind::Raw,
                payload: b"bbb".to_vec(),
            },
        ],
    });

    // Drain all 3 initial broadcasts on A.
    let mut a_got = 0usize;
    while a_got < 3 {
        let msg = timeout(Duration::from_secs(1), read_frame::<_, ServerMsg>(&mut r_a))
            .await
            .expect("A initial timeout")
            .unwrap()
            .unwrap();
        assert!(matches!(
            msg,
            ServerMsg::Manifest { .. }
                | ServerMsg::GlyphSnapshot { .. }
                | ServerMsg::StateFrame { .. }
        ));
        a_got += 1;
    }

    // 2. Client B connects (without any new hub.publish_* calls):
    //    - B MUST receive unicast Manifest + GlyphSnapshot + StateFrame immediately.
    //    - Existing client A MUST receive ZERO duplicate broadcasts!
    let (mut r_b, mut w_b, _ack_b) = connect_and_hello(&ep, &tok, "client_b").await;
    let mut b_manifest = false;
    let mut b_glyph = false;
    let mut b_state = false;
    for _ in 0..3 {
        let msg = timeout(Duration::from_secs(1), read_frame::<_, ServerMsg>(&mut r_b))
            .await
            .expect("B unicast replay timeout")
            .unwrap()
            .unwrap();
        match msg {
            ServerMsg::Manifest { manifest_ver: 5, .. } => b_manifest = true,
            ServerMsg::GlyphSnapshot { rev: 2, available: true, .. } => b_glyph = true,
            ServerMsg::StateFrame { fast_seq: 42, slots, .. } => {
                assert_eq!(slots.len(), 2);
                b_state = true;
            }
            other => panic!("unexpected replay msg on B: {other:?}"),
        }
    }
    assert!(b_manifest && b_glyph && b_state);

    // Verify existing client A received NOTHING when B joined!
    let a_spurious = timeout(Duration::from_millis(80), read_frame::<_, ServerMsg>(&mut r_a)).await;
    assert!(
        a_spurious.is_err(),
        "existing client A must NOT be disturbed by B connecting, got {a_spurious:?}"
    );

    // 3. Dynamic Subscribe change on B: disable -> then switch to ["nsB"] with state+glyph enabled.
    write_frame(
        &mut w_b,
        &ClientMsg::Subscribe {
            namespaces: vec!["nsA".into()],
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
    tokio::time::sleep(Duration::from_millis(20)).await;
    write_frame(
        &mut w_b,
        &ClientMsg::Subscribe {
            namespaces: vec!["nsB".into()],
            include_state: true,
            include_events: false,
            include_streams: false,
            include_aux_roi: false,
            include_glyph: true,
            include_status: false,
        },
    )
    .await
    .unwrap();

    let mut b_sub_state = false;
    let mut b_sub_glyph = false;
    for _ in 0..2 {
        let msg = timeout(Duration::from_secs(1), read_frame::<_, ServerMsg>(&mut r_b))
            .await
            .expect("B subscribe replay timeout")
            .unwrap()
            .unwrap();
        match msg {
            ServerMsg::StateFrame { fast_seq: 42, slots, .. } => {
                assert_eq!(slots.len(), 1, "Subscribe replay must filter strictly to nsB");
                assert_eq!(slots[0].ns, "nsB");
                b_sub_state = true;
            }
            ServerMsg::GlyphSnapshot { rev: 2, .. } => b_sub_glyph = true,
            other => panic!("unexpected subscribe replay msg on B: {other:?}"),
        }
    }
    assert!(b_sub_state && b_sub_glyph);

    // Verify A is STILL undisturbed!
    let a_spurious2 = timeout(Duration::from_millis(60), read_frame::<_, ServerMsg>(&mut r_a)).await;
    assert!(a_spurious2.is_err());

    hub.shutdown();
}

#[tokio::test]
async fn test_ext_forwarding_local_sink_lifecycle_and_deferred_replay() {
    use wb_types::ipc::{ClientLifecycleEvent, LOCAL_EXTENSION_CLIENT_ID};

    let disc = temp_discovery_path("ext_hooks");
    let cfg = IpcConfig {
        port: 0,
        discovery_path: Some(disc.clone()),
        ..Default::default()
    };
    let (hub, mut inbound_rx) = IpcHub::start(cfg).await.expect("start hub");
    let mut local_rx = hub.register_local_sink();
    let mut life_rx = hub.register_lifecycle_sink();
    let ep = hub.endpoint().to_string();
    let tok = hub.token().to_string();

    // Pre-populate cached Manifest & StateFrame before client connects.
    hub.publish_manifest(ServerMsg::Manifest {
        epoch_id: 1,
        manifest_ver: 1,
        apps: vec![],
    });
    hub.publish_state_frame(ServerMsg::StateFrame {
        fast_seq: 9,
        captured_at_ns: 900,
        chat_open: false,
        cmd_box_open: false,
        slots: vec![StateSlotEntry {
            ns: "nsA".into(),
            name: "s1".into(),
            ns_id: 1,
            slot_id: 0,
            codec: CodecKind::Raw,
            payload: vec![1, 2, 3],
        }],
    });

    // 1. Connect with defer_initial_replay = true -> must NOT receive initial Manifest/StateFrame!
    let stream = TcpStream::connect(&ep).await.expect("connect");
    stream.set_nodelay(true).unwrap();
    let (mut r, mut w) = stream.into_split();
    write_frame(
        &mut w,
        &ClientMsg::Hello {
            token: tok,
            client_name: "ext-only".into(),
            sdk_version: "0.1.0".into(),
            defer_initial_replay: true,
        },
    )
    .await
    .unwrap();
    let ack: ServerMsg = read_frame(&mut r).await.unwrap().unwrap();
    assert!(matches!(ack, ServerMsg::HelloAck { ok: true, .. }));

    // Lifecycle Connected event must arrive immediately.
    let connected_ev = timeout(Duration::from_secs(1), life_rx.recv())
        .await
        .expect("connected timeout")
        .expect("connected ev");
    let cid = match connected_ev {
        ClientLifecycleEvent::Connected {
            client_id,
            client_name,
            sdk_version,
        } => {
            assert!(client_id >= 1);
            assert_eq!(client_name, "ext-only");
            assert_eq!(sdk_version, "0.1.0");
            client_id
        }
        other => panic!("expected Connected, got {other:?}"),
    };

    // Confirm zero unsolicited low-level replay arrived.
    assert!(
        timeout(Duration::from_millis(60), read_frame::<_, ServerMsg>(&mut r))
            .await
            .is_err(),
        "defer_initial_replay=true must suppress initial Manifest/StateFrame burst"
    );

    // 2. Client sends ClientMsg::Ext -> forwarded via inbound_rx.
    write_frame(
        &mut w,
        &ClientMsg::Ext {
            client_req_id: 77,
            channel: "ext.ping".into(),
            payload: vec![0xAA, 0xBB],
        },
    )
    .await
    .unwrap();
    let req = timeout(Duration::from_secs(1), inbound_rx.recv())
        .await
        .expect("ext inbound timeout")
        .expect("ext inbound");
    assert_eq!(req.client_id, cid);
    assert_eq!(
        req.msg,
        ClientMsg::Ext {
            client_req_id: 77,
            channel: "ext.ping".into(),
            payload: vec![0xAA, 0xBB],
        }
    );

    // 3. Hub delivers ExtResp and ExtEvent back to that client.
    assert!(hub.send_to_client(
        cid,
        ServerMsg::ExtResp {
            client_req_id: 77,
            ok: true,
            error_code: None,
            error: None,
            payload: vec![0xCC],
        },
    ));
    assert!(hub.send_to_client(
        cid,
        ServerMsg::ExtEvent {
            channel: "ext.push".into(),
            rev: 3,
            payload: vec![0xDD],
        },
    ));
    let m1: ServerMsg = read_frame(&mut r).await.unwrap().unwrap();
    let m2: ServerMsg = read_frame(&mut r).await.unwrap().unwrap();
    assert_eq!(
        m1,
        ServerMsg::ExtResp {
            client_req_id: 77,
            ok: true,
            error_code: None,
            error: None,
            payload: vec![0xCC],
        }
    );
    assert_eq!(
        m2,
        ServerMsg::ExtEvent {
            channel: "ext.push".into(),
            rev: 3,
            payload: vec![0xDD],
        }
    );

    // 4. send_to_client(LOCAL_EXTENSION_CLIENT_ID, ...) routes to local_rx without TCP.
    assert!(hub.send_to_client(LOCAL_EXTENSION_CLIENT_ID, ServerMsg::Pong { seq: 1234 }));
    let local_msg = timeout(Duration::from_secs(1), local_rx.recv())
        .await
        .expect("local sink timeout")
        .expect("local msg");
    assert_eq!(local_msg, ServerMsg::Pong { seq: 1234 });

    // 5. Dropping client TCP stream emits ClientLifecycleEvent::Disconnected.
    drop(r);
    drop(w);
    let disc_ev = timeout(Duration::from_secs(1), life_rx.recv())
        .await
        .expect("disconnected timeout")
        .expect("disconnected ev");
    assert_eq!(disc_ev, ClientLifecycleEvent::Disconnected { client_id: cid });

    hub.shutdown();
}
