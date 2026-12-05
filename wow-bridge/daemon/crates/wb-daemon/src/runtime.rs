use std::path::PathBuf;
use std::sync::mpsc::Receiver as StdReceiver;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot};
use tracing::{error, info, warn};
use wb_capture::create_capture_backend;
use wb_input::{create_injector, ChatStateProbe};
use wb_ipc::{resolve_discovery_path, IpcConfig, IpcHub};
use wb_types::capture::{CaptureBackend, CaptureBackendKind, CaptureConfig};
use wb_types::input::{UplinkInjector, UplinkMode};
use wb_types::ipc::{
    ClientLifecycleEvent, ClientMsg, CongestionLevel, ControlAction, DaemonStatusPayload,
    ServerMsg, LOCAL_EXTENSION_CLIENT_ID,
};
use wb_types::proto::{PacketKind, StreamMode};
use wb_types::tray::{TrayCommand, TrayController, TraySnapshot};
use wb_types::WbResult;

use crate::config::DaemonConfig;
use crate::extension::{DaemonExtension, ExtensionAction, ExtensionContext};
use crate::lock::SingleInstanceLock;
use crate::logging::{open_logs_folder, resolve_log_dir};
use crate::optical::{now_unix_ns, ExtraMetricsInput, OpticalEngine};
use crate::synthetic_sim::create_synthetic_pair;
use crate::uplink::UplinkArbiter;
use crate::uplink_worker::{LiveUplinkGate, UplinkWorker};

/// Started daemon runtime info returned to tests or supervisor code.
#[derive(Debug, Clone)]
pub struct StartedDaemonInfo {
    pub endpoint: String,
    pub discovery_path: PathBuf,
    pub token: String,
}

/// Run the complete `wow-bridge-daemon` orchestration loop until `shutdown_rx` fires or
/// `TrayCommand::Quit` is received.
pub async fn run_daemon(
    config: DaemonConfig,
    tray: Box<dyn TrayController>,
    tray_rx: Option<StdReceiver<TrayCommand>>,
    shutdown_rx: oneshot::Receiver<()>,
    ready_tx: Option<oneshot::Sender<StartedDaemonInfo>>,
) -> WbResult<()> {
    run_daemon_with_extension(config, tray, tray_rx, shutdown_rx, ready_tx, None).await
}

/// Run the complete `wow-bridge-daemon` orchestration loop with an optional in-process
/// business-agnostic [`DaemonExtension`].
pub async fn run_daemon_with_extension(
    config: DaemonConfig,
    mut tray: Box<dyn TrayController>,
    tray_rx: Option<StdReceiver<TrayCommand>>,
    mut shutdown_rx: oneshot::Receiver<()>,
    ready_tx: Option<oneshot::Sender<StartedDaemonInfo>>,
    mut ext: Option<Box<dyn DaemonExtension>>,
) -> WbResult<()> {
    let discovery_path = match config.discovery_path.clone() {
        Some(p) => p,
        None => resolve_discovery_path()?,
    };
    let log_dir = resolve_log_dir(&discovery_path);

    let _instance_lock = if config.no_lock {
        None
    } else {
        Some(SingleInstanceLock::acquire_for_discovery(&discovery_path)?)
    };

    let ipc_cfg = IpcConfig {
        port: config.ipc_port,
        daemon_version: env!("CARGO_PKG_VERSION").to_string(),
        discovery_path: Some(discovery_path),
        ..IpcConfig::default()
    };
    let (hub, mut inbound_rx) = IpcHub::start(ipc_cfg).await?;
    let mut local_rpc_rx: Option<mpsc::UnboundedReceiver<ServerMsg>> =
        ext.as_ref().map(|_| hub.register_local_sink());
    let mut lifecycle_rx: Option<mpsc::UnboundedReceiver<ClientLifecycleEvent>> =
        ext.as_ref().map(|_| hub.register_lifecycle_sink());
    let mut ext_actions: Vec<ExtensionAction> = Vec::new();
    let ext_name = ext.as_ref().map(|e| e.name());

    let is_synthetic = config.capture_kind == CaptureBackendKind::Synthetic;
    // P0: Dedicated non-blocking UplinkWorker thread + live atomic/Win32 foreground gate.
    let live_gate = LiveUplinkGate::new(
        config.uplink_mode,
        config.window_title.clone(),
        !is_synthetic,
    );

    live_gate.set_focus_on_command(config.focus_on_command);

    let (mut capture, injector): (Box<dyn CaptureBackend>, Box<dyn UplinkInjector>) = if is_synthetic
    {
        create_synthetic_pair(config.synthetic_drop_chunk)
    } else {
        let cap_cfg = CaptureConfig {
            kind: config.capture_kind,
            target_fps: config.target_fps as f32,
            window_title: config.window_title.clone(),
            ..CaptureConfig::default()
        };
        let cap = create_capture_backend(&cap_cfg)?;
        let probe_gate = std::sync::Arc::clone(&live_gate);
        let chat_probe: ChatStateProbe = std::sync::Arc::new(move || probe_gate.optical_chat_open());
        let inj = create_injector(config.input_method, Some(chat_probe))?;
        (cap, inj)
    };

    let capture_backend_name = capture.backend_name().to_string();
    let injector_name = injector.injector_name();

    let (worker, mut worker_out_rx) = UplinkWorker::spawn(injector, live_gate.clone());

    info!(
        capture = %capture_backend_name,
        injector = injector_name,
        input_method = ?config.input_method,
        mode = ?config.uplink_mode,
        endpoint = %hub.endpoint(),
        extension = ext_name.unwrap_or("none"),
        logs = %log_dir.display(),
        "wow-bridge-daemon started"
    );

    if let Some(tx) = ready_tx {
        let _ = tx.send(StartedDaemonInfo {
            endpoint: hub.endpoint().to_string(),
            discovery_path: hub.discovery_path().to_path_buf(),
            token: hub.token().to_string(),
        });
    }

    let mut optical = OpticalEngine::new();
    let mut arbiter = UplinkArbiter::new(worker, live_gate.clone());
    let mut uplink_mode = config.uplink_mode;
    let mut last_congestion = CongestionLevel::None;

    let frame_period = Duration::from_secs_f64(1.0 / f64::from(config.target_fps.max(1)));
    let mut capture_tick = tokio::time::interval(frame_period);
    capture_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut last_status_push = Instant::now() - Duration::from_secs(1);
    let mut last_client_count = usize::MAX;
    let mut last_state_frame: Option<ServerMsg> = None;
    let mut status_dirty = true;

    loop {
        tokio::select! {
            biased;

            _ = &mut shutdown_rx => {
                info!("shutdown signal received");
                break;
            }

            Some(outcome) = worker_out_rx.recv() => {
                arbiter.on_worker_outcome(outcome, &hub);
            }

            Some(local_msg) = recv_opt(&mut local_rpc_rx) => {
                if let Some(extension) = ext.as_deref_mut() {
                    let mut ctx = ExtensionContext {
                        uplink_mode,
                        actions: &mut ext_actions,
                    };
                    extension.on_local_rpc_msg(local_msg, &mut ctx);
                    drain_ext_actions(
                        &mut ext_actions,
                        &hub,
                        &mut optical,
                        &mut arbiter,
                        &live_gate,
                        &mut uplink_mode,
                        &mut status_dirty,
                    );
                }
            }

            Some(life_ev) = recv_opt(&mut lifecycle_rx) => {
                if let Some(extension) = ext.as_deref_mut() {
                    let mut ctx = ExtensionContext {
                        uplink_mode,
                        actions: &mut ext_actions,
                    };
                    extension.on_client_lifecycle(life_ev, &mut ctx);
                    drain_ext_actions(
                        &mut ext_actions,
                        &hub,
                        &mut optical,
                        &mut arbiter,
                        &live_gate,
                        &mut uplink_mode,
                        &mut status_dirty,
                    );
                }
            }

            Some(req) = inbound_rx.recv() => {
                match req.msg {
                    ClientMsg::Query {
                        client_req_id,
                        items,
                        idle_timeout_ms,
                        max_retries,
                        retry_on_chunk_loss,
                        max_sack_rounds,
                    } => {
                        arbiter.handle_query(
                            req.client_id,
                            client_req_id,
                            items,
                            idle_timeout_ms,
                            max_retries,
                            retry_on_chunk_loss,
                            max_sack_rounds,
                            &hub,
                        );
                    }
                    ClientMsg::Call {
                        client_req_id,
                        ns,
                        method,
                        params,
                        codec: _,
                        allow_hardware_click,
                        streaming,
                        idle_timeout_ms,
                        max_sack_rounds,
                    } => {
                        arbiter.handle_call(
                            req.client_id,
                            client_req_id,
                            ns,
                            method,
                            params,
                            allow_hardware_click,
                            streaming,
                            idle_timeout_ms,
                            max_sack_rounds,
                            &hub,
                        );
                    }
                    ClientMsg::Control { action } => {
                        let prev_mode = uplink_mode;
                        apply_control_action(
                            action,
                            &mut optical,
                            &mut arbiter,
                            &live_gate,
                            &mut uplink_mode,
                        );
                        status_dirty = true;
                        if uplink_mode != prev_mode {
                            if let Some(extension) = ext.as_deref_mut() {
                                let mut ctx = ExtensionContext {
                                    uplink_mode,
                                    actions: &mut ext_actions,
                                };
                                extension.on_uplink_mode_changed(uplink_mode, &mut ctx);
                                drain_ext_actions(
                                    &mut ext_actions,
                                    &hub,
                                    &mut optical,
                                    &mut arbiter,
                                    &live_gate,
                                    &mut uplink_mode,
                                    &mut status_dirty,
                                );
                            }
                        }
                    }
                    ClientMsg::PressKey {
                        client_req_id,
                        key,
                        modifiers,
                        hold_ms,
                        ttl_ms,
                    } => {
                        arbiter.handle_press_key(
                            req.client_id,
                            client_req_id,
                            key,
                            modifiers,
                            hold_ms,
                            ttl_ms,
                            &hub,
                        );
                    }
                    ClientMsg::Ext {
                        client_req_id,
                        channel,
                        payload,
                    } => {
                        if let Some(extension) = ext.as_deref_mut() {
                            let mut ctx = ExtensionContext {
                                uplink_mode,
                                actions: &mut ext_actions,
                            };
                            extension.on_ext_request(
                                req.client_id,
                                client_req_id,
                                &channel,
                                &payload,
                                &mut ctx,
                            );
                            drain_ext_actions(
                                &mut ext_actions,
                                &hub,
                                &mut optical,
                                &mut arbiter,
                                &live_gate,
                                &mut uplink_mode,
                                &mut status_dirty,
                            );
                        } else {
                            let _ = hub.send_to_client(
                                req.client_id,
                                ServerMsg::ExtResp {
                                    client_req_id,
                                    ok: false,
                                    error_code: Some("NO_EXTENSION".into()),
                                    error: Some("no daemon extension is loaded".into()),
                                    payload: Vec::new(),
                                },
                            );
                        }
                    }
                    _ => {}
                }
            }

            _ = capture_tick.tick() => {
                // 1. Drain tray commands (non-blocking).
                let mut should_quit = false;
                if let Some(rx) = &tray_rx {
                    while let Ok(cmd) = rx.try_recv() {
                        match cmd {
                            TrayCommand::TogglePause => {
                                let next = !optical.is_paused();
                                optical.set_paused(next);
                                live_gate.set_paused(next);
                                status_dirty = true;
                            }
                            TrayCommand::ForceRelocate => {
                                optical.force_relocate();
                                status_dirty = true;
                            }
                            TrayCommand::SetUplinkMode(mode) => {
                                let prev_mode = uplink_mode;
                                uplink_mode = mode;
                                live_gate.set_mode(mode);
                                if mode == UplinkMode::ReadOnly {
                                    arbiter.release_all();
                                }
                                info!(mode = ?uplink_mode, "uplink mode changed via tray");
                                status_dirty = true;
                                if uplink_mode != prev_mode {
                                    if let Some(extension) = ext.as_deref_mut() {
                                        let mut ctx = ExtensionContext {
                                            uplink_mode,
                                            actions: &mut ext_actions,
                                        };
                                        extension.on_uplink_mode_changed(uplink_mode, &mut ctx);
                                        drain_ext_actions(
                                            &mut ext_actions,
                                            &hub,
                                            &mut optical,
                                            &mut arbiter,
                                            &live_gate,
                                            &mut uplink_mode,
                                            &mut status_dirty,
                                        );
                                    }
                                }
                            }
                            TrayCommand::SetFocusOnCommand(enabled) => {
                                live_gate.set_focus_on_command(enabled);
                                status_dirty = true;
                            }
                            TrayCommand::SyncManifest => {
                                let _ = arbiter.request_sync_manifest(true);
                            }
                            TrayCommand::OpenLogs => {
                                info!(dir = %log_dir.display(), "opening logs directory");
                                open_logs_folder(&log_dir);
                            }
                            TrayCommand::Quit => {
                                should_quit = true;
                            }
                        }
                    }
                }
                if should_quit {
                    info!("quit requested from system tray");
                    break;
                }

                // 2. Emergency hardware Kill Switch check: instantly revert to ReadOnly & release keys.
                if uplink_mode == UplinkMode::Interactive && arbiter.is_kill_switch_pressed() {
                    warn!("emergency kill switch triggered; reverting to ReadOnly mode");
                    uplink_mode = UplinkMode::ReadOnly;
                    live_gate.set_mode(UplinkMode::ReadOnly);
                    arbiter.release_all();
                    status_dirty = true;
                    if let Some(extension) = ext.as_deref_mut() {
                        let mut ctx = ExtensionContext {
                            uplink_mode,
                            actions: &mut ext_actions,
                        };
                        extension.on_uplink_mode_changed(UplinkMode::ReadOnly, &mut ctx);
                        drain_ext_actions(
                            &mut ext_actions,
                            &hub,
                            &mut optical,
                            &mut arbiter,
                            &live_gate,
                            &mut uplink_mode,
                            &mut status_dirty,
                        );
                    }
                }

                // 3. Run optical capture & decode tick (NEVER blocked by uplink sleeps!).
                live_gate.service_focus_request(|| capture.request_foreground());
                optical.set_emit_aux_roi(hub.has_aux_roi_subscribers());
                let tick_out = optical.tick(capture.as_mut());
                let tel = optical.telemetry();
                live_gate.update_telemetry(&tel);

                if tick_out.epoch_changed {
                    last_state_frame = None;
                    hub.clear_state_frame();
                    hub.set_glyph_snapshot(None);
                    if tick_out.manifest_updated.is_none() {
                        let _ = arbiter.request_sync_manifest(false);
                    }
                    if let Some(extension) = ext.as_deref_mut() {
                        let mut ctx = ExtensionContext {
                            uplink_mode,
                            actions: &mut ext_actions,
                        };
                        extension.on_epoch_changed(&mut ctx);
                        drain_ext_actions(
                            &mut ext_actions,
                            &hub,
                            &mut optical,
                            &mut arbiter,
                            &live_gate,
                            &mut uplink_mode,
                            &mut status_dirty,
                        );
                    }
                }

                if let Some(state_frame) = tick_out.state_frame {
                    last_state_frame = Some(state_frame.clone());
                    tap_ext_server_msg(
                        &mut ext,
                        &state_frame,
                        &mut ext_actions,
                        &hub,
                        &mut optical,
                        &mut arbiter,
                        &live_gate,
                        &mut uplink_mode,
                        &mut status_dirty,
                    );
                    hub.publish_state_frame(state_frame);
                }

                for aux in tick_out.aux_rois {
                    hub.publish_aux_roi(aux);
                }

                if let Some(glyph_delta) = tick_out.glyph_delta {
                    hub.set_glyph_snapshot(Some(optical.glyph.snapshot(now_unix_ns())));
                    tap_ext_server_msg(
                        &mut ext,
                        &glyph_delta,
                        &mut ext_actions,
                        &hub,
                        &mut optical,
                        &mut arbiter,
                        &live_gate,
                        &mut uplink_mode,
                        &mut status_dirty,
                    );
                    hub.publish_glyph(glyph_delta);
                }

                if let Some(snap) = tick_out.manifest_updated {
                    let manifest_msg = ServerMsg::Manifest {
                        epoch_id: snap.epoch_id,
                        manifest_ver: snap.manifest_ver,
                        apps: snap.apps,
                    };
                    tap_ext_server_msg(
                        &mut ext,
                        &manifest_msg,
                        &mut ext_actions,
                        &hub,
                        &mut optical,
                        &mut arbiter,
                        &live_gate,
                        &mut uplink_mode,
                        &mut status_dirty,
                    );
                    hub.publish_manifest(manifest_msg);
                    // Re-resolve & republish latest cached StateFrame so slots decoded before Manifest
                    // immediately appear under their human-readable (ns, name) even when idle!
                    if let Some(ServerMsg::StateFrame {
                        fast_seq,
                        captured_at_ns,
                        chat_open,
                        cmd_box_open,
                        slots,
                    }) = &mut last_state_frame
                    {
                        for s in slots.iter_mut() {
                            s.ns = optical.manifest.ns_name(s.ns_id);
                            s.name = optical.manifest.state_name(s.ns_id, s.slot_id);
                        }
                        let resolved_sf = ServerMsg::StateFrame {
                            fast_seq: *fast_seq,
                            captured_at_ns: *captured_at_ns,
                            chat_open: *chat_open,
                            cmd_box_open: *cmd_box_open,
                            slots: slots.clone(),
                        };
                        tap_ext_server_msg(
                            &mut ext,
                            &resolved_sf,
                            &mut ext_actions,
                            &hub,
                            &mut optical,
                            &mut arbiter,
                            &live_gate,
                            &mut uplink_mode,
                            &mut status_dirty,
                        );
                        hub.publish_state_frame(resolved_sf);
                    }
                }

                let received_at_ns = now_unix_ns();
                for msg in &tick_out.completed {
                    if arbiter.on_completed_message(msg, &optical.manifest, &hub) {
                        continue;
                    }
                    match msg.kind {
                        PacketKind::Event => {
                            let ev_msg = ServerMsg::Event {
                                ns: optical.manifest.ns_name(msg.ns_id),
                                name: optical.manifest.event_name(msg.ns_id, msg.topic_id),
                                ns_id: msg.ns_id,
                                topic_id: msg.topic_id,
                                seq: msg.corr_id,
                                lost: msg.event_lost,
                                received_at_ns,
                                codec: msg.codec,
                                payload: msg.payload.clone(),
                            };
                            tap_ext_server_msg(
                                &mut ext,
                                &ev_msg,
                                &mut ext_actions,
                                &hub,
                                &mut optical,
                                &mut arbiter,
                                &live_gate,
                                &mut uplink_mode,
                                &mut status_dirty,
                            );
                            hub.publish_event(ev_msg);
                        }
                        PacketKind::Stream | PacketKind::Publish => {
                            let mode = if msg.kind == PacketKind::Publish {
                                StreamMode::Latest
                            } else {
                                StreamMode::Ordered
                            };
                            let st_msg = ServerMsg::Stream {
                                ns: optical.manifest.ns_name(msg.ns_id),
                                name: optical.manifest.stream_name(msg.ns_id, msg.topic_id),
                                ns_id: msg.ns_id,
                                topic_id: msg.topic_id,
                                mode,
                                seq: msg.corr_id,
                                chunk_count: msg.chunk_count,
                                received_at_ns,
                                codec: msg.codec,
                                payload: msg.payload.clone(),
                            };
                            tap_ext_server_msg(
                                &mut ext,
                                &st_msg,
                                &mut ext_actions,
                                &hub,
                                &mut optical,
                                &mut arbiter,
                                &live_gate,
                                &mut uplink_mode,
                                &mut status_dirty,
                            );
                            hub.publish_stream(st_msg);
                        }
                        _ => {}
                    }
                }

                // 4. Advance RPC timers, CallProgress, SACK `/wb9 r`, and Query early retries.
                arbiter.on_tick(
                    &tick_out.response_progress,
                    tick_out.block_loss_delta,
                    &optical.reassembler,
                    &hub,
                );

                // 5. Push Status (+ rich ChannelMetrics) and TraySnapshot periodically or on change.
                //    (Initial Manifest / StateFrame / GlyphSnapshot replay is handled via targeted
                //     unicast directly inside `IpcHub` on `Hello` and `Subscribe`.)
                let clients = hub.connected_clients_snapshot();
                if clients.len() != last_client_count {
                    last_client_count = clients.len();
                    status_dirty = true;
                }

                if status_dirty || last_status_push.elapsed() >= Duration::from_millis(250) {
                    status_dirty = false;
                    last_status_push = Instant::now();

                    let (rpc_last, rpc_avg, rpc_p95) = arbiter.rpc_rtt_stats();
                    let metrics = optical.build_channel_metrics(ExtraMetricsInput {
                        capture_backend: capture.backend_name().to_string(),
                        uplink_queue_depth: arbiter.uplink_queue_depth(),
                        pending_rpc_count: arbiter.pending_rpc_count(),
                        sack_retransmits: arbiter.sack_retransmits(),
                        uplink_inject_ms_avg: arbiter.inject_ms_avg(),
                        rpc_rtt_ms_last: rpc_last,
                        rpc_rtt_ms_avg: rpc_avg,
                        rpc_rtt_ms_p95: rpc_p95,
                        ipc_evicted_clients: hub.evicted_slow_clients(),
                    });

                    if metrics.congestion != last_congestion {
                        if metrics.congestion == CongestionLevel::None {
                            info!("channel congestion cleared");
                        } else {
                            warn!(
                                level = ?metrics.congestion,
                                reasons = ?metrics.congestion_reasons,
                                fast_hz = metrics.fast_hz,
                                data_kbps = metrics.data_kbps,
                                pipeline_p95_ms = metrics.pipeline_delay_ms_p95,
                                "channel congestion detected"
                            );
                        }
                        last_congestion = metrics.congestion;
                    }

                    let status = DaemonStatusPayload {
                        lock_state: tel.lock_state,
                        uplink_mode,
                        foreground_ok: tel.foreground_ok,
                        focus_on_command: live_gate.focus_on_command(),
                        fps: tel.fps,
                        crc_pass_rate: tel.crc_pass_rate,
                        kbps: tel.kbps,
                        frames_dropped: tel.frames_dropped,
                        connected_clients: clients.len(),
                        active_lanes: tel.active_lanes.clone(),
                        last_error: tel.last_error.clone(),
                        metrics,
                    };
                    if ext.is_some() {
                        let status_msg = ServerMsg::Status(status.clone());
                        tap_ext_server_msg(
                            &mut ext,
                            &status_msg,
                            &mut ext_actions,
                            &hub,
                            &mut optical,
                            &mut arbiter,
                            &live_gate,
                            &mut uplink_mode,
                            &mut status_dirty,
                        );
                    }
                    hub.publish_status(status);

                    let tray_snap = TraySnapshot {
                        lock_state: tel.lock_state,
                        uplink_mode,
                        foreground_ok: tel.foreground_ok,
                        focus_on_command: live_gate.focus_on_command(),
                        fps: tel.fps,
                        crc_pass_rate: tel.crc_pass_rate,
                        kbps: tel.kbps,
                        frames_dropped: tel.frames_dropped,
                        active_lanes: tel.active_lanes,
                        clients,
                        last_error: tel.last_error,
                    };
                    if let Err(e) = tray.update(tray_snap) {
                        error!(error = %e, "tray update failed");
                    }
                }

                // 6. Drive periodic non-blocking extension tick.
                if let Some(extension) = ext.as_deref_mut() {
                    let mut ctx = ExtensionContext {
                        uplink_mode,
                        actions: &mut ext_actions,
                    };
                    extension.on_tick(&mut ctx);
                    drain_ext_actions(
                        &mut ext_actions,
                        &hub,
                        &mut optical,
                        &mut arbiter,
                        &live_gate,
                        &mut uplink_mode,
                        &mut status_dirty,
                    );
                }
            }
        }
    }

    // Graceful teardown: shut down worker (releases inputs), shut down tray & IPC, remove daemon.json.
    arbiter.shutdown();
    tray.shutdown();
    hub.shutdown();
    info!("wow-bridge-daemon stopped cleanly");
    Ok(())
}

async fn recv_opt<T>(rx: &mut Option<mpsc::UnboundedReceiver<T>>) -> Option<T> {
    match rx {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

#[allow(clippy::too_many_arguments)]
fn tap_ext_server_msg(
    ext: &mut Option<Box<dyn DaemonExtension>>,
    msg: &ServerMsg,
    ext_actions: &mut Vec<ExtensionAction>,
    hub: &IpcHub,
    optical: &mut OpticalEngine,
    arbiter: &mut UplinkArbiter,
    live_gate: &LiveUplinkGate,
    uplink_mode: &mut UplinkMode,
    status_dirty: &mut bool,
) {
    if let Some(extension) = ext.as_deref_mut() {
        let mut ctx = ExtensionContext {
            uplink_mode: *uplink_mode,
            actions: ext_actions,
        };
        extension.on_server_msg(msg, &mut ctx);
        drain_ext_actions(
            ext_actions,
            hub,
            optical,
            arbiter,
            live_gate,
            uplink_mode,
            status_dirty,
        );
    }
}

fn drain_ext_actions(
    actions: &mut Vec<ExtensionAction>,
    hub: &IpcHub,
    optical: &mut OpticalEngine,
    arbiter: &mut UplinkArbiter,
    live_gate: &LiveUplinkGate,
    uplink_mode: &mut UplinkMode,
    status_dirty: &mut bool,
) {
    for action in actions.drain(..) {
        match action {
            ExtensionAction::SendExtResp {
                client_id,
                client_req_id,
                ok,
                error_code,
                error,
                payload,
            } => {
                let _ = hub.send_to_client(
                    client_id,
                    ServerMsg::ExtResp {
                        client_req_id,
                        ok,
                        error_code,
                        error,
                        payload,
                    },
                );
            }
            ExtensionAction::SendExtEvent {
                client_id,
                channel,
                rev,
                payload,
            } => {
                let _ = hub.send_to_client(
                    client_id,
                    ServerMsg::ExtEvent {
                        channel,
                        rev,
                        payload,
                    },
                );
            }
            ExtensionAction::LocalQuery {
                local_req_id,
                items,
                idle_timeout_ms,
                max_retries,
                retry_on_chunk_loss,
                max_sack_rounds,
            } => {
                arbiter.handle_query(
                    LOCAL_EXTENSION_CLIENT_ID,
                    local_req_id,
                    items,
                    idle_timeout_ms,
                    max_retries,
                    retry_on_chunk_loss,
                    max_sack_rounds,
                    hub,
                );
            }
            ExtensionAction::LocalCall {
                local_req_id,
                ns,
                method,
                params,
                codec: _,
                allow_hardware_click,
                streaming,
                idle_timeout_ms,
                max_sack_rounds,
            } => {
                arbiter.handle_call(
                    LOCAL_EXTENSION_CLIENT_ID,
                    local_req_id,
                    ns,
                    method,
                    params,
                    allow_hardware_click,
                    streaming,
                    idle_timeout_ms,
                    max_sack_rounds,
                    hub,
                );
            }
            ExtensionAction::LocalPressKey {
                local_req_id,
                key,
                modifiers,
                hold_ms,
                ttl_ms,
            } => {
                arbiter.handle_press_key(
                    LOCAL_EXTENSION_CLIENT_ID,
                    local_req_id,
                    key,
                    modifiers,
                    hold_ms,
                    ttl_ms,
                    hub,
                );
            }
            ExtensionAction::LocalControl { action } => {
                apply_control_action(action, optical, arbiter, live_gate, uplink_mode);
                *status_dirty = true;
            }
        }
    }
}

fn apply_control_action(
    action: ControlAction,
    optical: &mut OpticalEngine,
    arbiter: &mut UplinkArbiter,
    live_gate: &LiveUplinkGate,
    uplink_mode: &mut UplinkMode,
) {
    match action {
        ControlAction::Pause => {
            optical.set_paused(true);
            live_gate.set_paused(true);
        }
        ControlAction::Resume => {
            optical.set_paused(false);
            live_gate.set_paused(false);
        }
        ControlAction::Relocate => optical.force_relocate(),
        ControlAction::SetReadonly => {
            *uplink_mode = UplinkMode::ReadOnly;
            live_gate.set_mode(UplinkMode::ReadOnly);
            arbiter.release_all();
            info!("uplink mode set to ReadOnly via IPC control");
        }
        ControlAction::SetInteractive => {
            *uplink_mode = UplinkMode::Interactive;
            live_gate.set_mode(UplinkMode::Interactive);
            info!("uplink mode set to Interactive via IPC control");
        }
        ControlAction::SyncManifest => {
            let _ = arbiter.request_sync_manifest(true);
        }
    }
}
