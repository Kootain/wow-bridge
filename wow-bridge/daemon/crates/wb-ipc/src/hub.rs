//! Multi-client Loopback TCP MessagePack Hub with per-client State conflation
//! and strict slow-consumer isolation.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Notify};
use tokio::time::timeout;
use tracing::{debug, info, warn};

use wb_types::ipc::{
    ClientLifecycleEvent, ClientMsg, DaemonStatusPayload, DiscoveryInfo, InboundClientRequest,
    ServerMsg, DEFAULT_IPC_PORT, LOCAL_EXTENSION_CLIENT_ID,
};
use wb_types::tray::ConnectedClientInfo;
use wb_types::WbResult;

use crate::codec::{read_frame, write_frame};
use crate::discovery::{generate_token_hex, now_unix_secs, resolve_discovery_path, DiscoveryGuard};

/// Configuration for starting the local IPC server.
#[derive(Debug, Clone)]
pub struct IpcConfig {
    /// Preferred localhost port (`DEFAULT_IPC_PORT = 19730`; falls back to `:0` if busy).
    pub port: u16,
    /// Daemon version string reported in `daemon.json` and `HelloAck`.
    pub daemon_version: String,
    /// Optional explicit discovery file path (defaults to OS path / `WOW_BRIDGE_DISCOVERY_FILE`).
    pub discovery_path: Option<PathBuf>,
    /// Bounded ordered FIFO capacity per client before evicting a stalled client.
    pub client_queue_capacity: usize,
    /// Maximum wait for initial `ClientMsg::Hello` handshake.
    pub hello_timeout: Duration,
    /// Per-frame socket write timeout (evicts clients whose OS TCP buffer is stalled).
    pub write_timeout: Duration,
    /// Inbound request channel capacity toward `wb-daemon`.
    pub inbound_capacity: usize,
}

impl Default for IpcConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_IPC_PORT,
            daemon_version: env!("CARGO_PKG_VERSION").to_string(),
            discovery_path: None,
            client_queue_capacity: 1024,
            hello_timeout: Duration::from_secs(3),
            write_timeout: Duration::from_secs(2),
            inbound_capacity: 512,
        }
    }
}

#[derive(Debug, Clone)]
struct Subscription {
    namespaces: HashSet<String>, // empty = ALL namespaces
    include_state: bool,
    include_events: bool,
    include_streams: bool,
    include_aux_roi: bool,
    include_glyph: bool,
    include_status: bool,
}

impl Default for Subscription {
    fn default() -> Self {
        Self {
            namespaces: HashSet::new(),
            include_state: true,
            include_events: true,
            include_streams: true,
            include_aux_roi: false,
            include_glyph: true,
            include_status: true,
        }
    }
}

impl Subscription {
    fn deferred() -> Self {
        Self {
            namespaces: HashSet::new(),
            include_state: false,
            include_events: false,
            include_streams: false,
            include_aux_roi: false,
            include_glyph: false,
            include_status: false,
        }
    }

    fn matches_ns(&self, ns: &str) -> bool {
        self.namespaces.is_empty() || self.namespaces.contains(ns)
    }

    fn filter_state_frame(&self, frame: &ServerMsg) -> Option<ServerMsg> {
        if !self.include_state {
            return None;
        }
        let ServerMsg::StateFrame {
            fast_seq,
            captured_at_ns,
            chat_open,
            cmd_box_open,
            slots,
        } = frame
        else {
            return None;
        };
        if self.namespaces.is_empty() {
            return Some(frame.clone());
        }
        let filtered: Vec<_> = slots
            .iter()
            .filter(|s| self.namespaces.contains(&s.ns))
            .cloned()
            .collect();
        if filtered.is_empty() {
            return None;
        }
        Some(ServerMsg::StateFrame {
            fast_seq: *fast_seq,
            captured_at_ns: *captured_at_ns,
            chat_open: *chat_open,
            cmd_box_open: *cmd_box_open,
            slots: filtered,
        })
    }
}

struct ClientSession {
    client_id: u64,
    client_name: String,
    sdk_version: String,
    sub: RwLock<Subscription>,
    /// Single-slot conflated StateFrame buffer (slow consumers always see latest, zero backlog).
    latest_state: StdMutex<Option<ServerMsg>>,
    state_notify: Notify,
    /// Bounded FIFO for ordered messages (events, streams, call results, status, manifest, aux_roi).
    ordered_tx: mpsc::Sender<ServerMsg>,
    /// Tracks whether initial cached `Manifest` has been sent to this client.
    initial_manifest_sent: AtomicBool,
    /// Signals writer + reader tasks to terminate this client cleanly.
    closed: AtomicBool,
    close_notify: Notify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendOutcome {
    Sent,
    Full,
    Closed,
}

impl ClientSession {
    fn push_state(&self, msg: ServerMsg) {
        if self.closed.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut slot) = self.latest_state.lock() {
            *slot = Some(msg);
        }
        self.state_notify.notify_one();
    }

    fn try_send_ordered(&self, msg: ServerMsg) -> SendOutcome {
        if self.closed.load(Ordering::Acquire) {
            return SendOutcome::Closed;
        }
        match self.ordered_tx.try_send(msg) {
            Ok(()) => SendOutcome::Sent,
            Err(mpsc::error::TrySendError::Full(_)) => SendOutcome::Full,
            Err(mpsc::error::TrySendError::Closed(_)) => SendOutcome::Closed,
        }
    }

    fn terminate(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.close_notify.notify_waiters();
        }
    }
}

struct HubInner {
    endpoint: SocketAddr,
    token: String,
    daemon_version: String,
    discovery_path: PathBuf,
    discovery: StdMutex<Option<DiscoveryGuard>>,
    clients: RwLock<HashMap<u64, Arc<ClientSession>>>,
    next_client_id: AtomicU64,
    evicted_slow_clients: AtomicU64,
    latest_status: RwLock<DaemonStatusPayload>,
    latest_manifest: RwLock<Option<ServerMsg>>,
    latest_state_frame: RwLock<Option<ServerMsg>>,
    latest_glyph_snapshot: RwLock<Option<ServerMsg>>,
    local_sink: StdMutex<Option<mpsc::UnboundedSender<ServerMsg>>>,
    lifecycle_tx: StdMutex<Option<mpsc::UnboundedSender<ClientLifecycleEvent>>>,
    shutdown_flag: AtomicBool,
    shutdown_notify: Notify,
}

/// Thread-safe, cloneable handle used by `wb-daemon` to fan out messages and manage the IPC server.
#[derive(Clone)]
pub struct IpcHub {
    inner: Arc<HubInner>,
}

impl IpcHub {
    /// Start listening on `127.0.0.1`, write `daemon.json`, and return `(IpcHub, inbound_requests_rx)`.
    pub async fn start(config: IpcConfig) -> WbResult<(Self, mpsc::Receiver<InboundClientRequest>)> {
        let preferred = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), config.port);
        let listener = match TcpListener::bind(preferred).await {
            Ok(l) => l,
            Err(_) => {
                let fallback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
                TcpListener::bind(fallback).await?
            }
        };
        let endpoint = listener.local_addr()?;
        let token = generate_token_hex()?;
        let discovery_path = match config.discovery_path {
            Some(p) => p,
            None => resolve_discovery_path()?,
        };
        let disc_info = DiscoveryInfo {
            pid: std::process::id(),
            version: config.daemon_version.clone(),
            endpoint: endpoint.to_string(),
            token: token.clone(),
            started_at_unix: now_unix_secs(),
        };
        let guard = DiscoveryGuard::write_atomic(discovery_path.clone(), disc_info)?;

        let inner = Arc::new(HubInner {
            endpoint,
            token,
            daemon_version: config.daemon_version.clone(),
            discovery_path,
            discovery: StdMutex::new(Some(guard)),
            clients: RwLock::new(HashMap::new()),
            next_client_id: AtomicU64::new(1),
            evicted_slow_clients: AtomicU64::new(0),
            latest_status: RwLock::new(DaemonStatusPayload::default()),
            latest_manifest: RwLock::new(None),
            latest_state_frame: RwLock::new(None),
            latest_glyph_snapshot: RwLock::new(None),
            local_sink: StdMutex::new(None),
            lifecycle_tx: StdMutex::new(None),
            shutdown_flag: AtomicBool::new(false),
            shutdown_notify: Notify::new(),
        });

        let (inbound_tx, inbound_rx) = mpsc::channel(config.inbound_capacity);
        let hub = Self {
            inner: Arc::clone(&inner),
        };

        info!(
            endpoint = %endpoint,
            discovery = %inner.discovery_path.display(),
            "wb-ipc listening on localhost"
        );

        tokio::spawn(accept_loop(
            listener,
            inner,
            inbound_tx,
            config.client_queue_capacity,
            config.hello_timeout,
            config.write_timeout,
        ));

        Ok((hub, inbound_rx))
    }

    pub fn endpoint(&self) -> SocketAddr {
        self.inner.endpoint
    }

    pub fn token(&self) -> &str {
        &self.inner.token
    }

    pub fn discovery_path(&self) -> &Path {
        &self.inner.discovery_path
    }

    pub fn evicted_slow_clients(&self) -> u64 {
        self.inner.evicted_slow_clients.load(Ordering::Relaxed)
    }

    /// Snapshot of currently authenticated clients (for tray menu & status reporting).
    pub fn connected_clients_snapshot(&self) -> Vec<ConnectedClientInfo> {
        let guard = self.inner.clients.read().unwrap();
        let mut list: Vec<ConnectedClientInfo> = guard
            .values()
            .map(|c| {
                let mut nss: Vec<String> = c.sub.read().unwrap().namespaces.iter().cloned().collect();
                nss.sort();
                ConnectedClientInfo {
                    client_id: c.client_id,
                    client_name: c.client_name.clone(),
                    sdk_version: c.sdk_version.clone(),
                    namespaces: nss,
                }
            })
            .collect();
        list.sort_by_key(|c| c.client_id);
        list
    }

    /// Non-blocking single-slot conflated broadcast of `ServerMsg::StateFrame`.
    /// Also caches the latest frame inside `IpcHub` for targeted unicast replay on `Hello` / `Subscribe`.
    pub fn publish_state_frame(&self, frame: ServerMsg) {
        *self.inner.latest_state_frame.write().unwrap() = Some(frame.clone());
        let sessions = self.snapshot_sessions();
        for sess in sessions {
            let filtered = sess.sub.read().unwrap().filter_state_frame(&frame);
            if let Some(msg) = filtered {
                sess.push_state(msg);
            }
        }
    }

    /// Clear cached `StateFrame` (e.g., on WoW `/reload` epoch transition).
    pub fn clear_state_frame(&self) {
        *self.inner.latest_state_frame.write().unwrap() = None;
    }

    /// Non-blocking namespace-filtered broadcast of `ServerMsg::Event`.
    pub fn publish_event(&self, event: ServerMsg) {
        let ns = match &event {
            ServerMsg::Event { ns, .. } => ns.as_str(),
            _ => return,
        };
        self.fanout_ordered(|sub| sub.include_events && sub.matches_ns(ns), &event);
    }

    /// Non-blocking namespace-filtered broadcast of `ServerMsg::Stream`.
    pub fn publish_stream(&self, stream: ServerMsg) {
        let ns = match &stream {
            ServerMsg::Stream { ns, .. } => ns.as_str(),
            _ => return,
        };
        self.fanout_ordered(|sub| sub.include_streams && sub.matches_ns(ns), &stream);
    }

    /// Returns `true` if at least one connected client currently subscribes to raw `AuxRoi` RGB frames.
    pub fn has_aux_roi_subscribers(&self) -> bool {
        self.snapshot_sessions()
            .iter()
            .any(|s| s.sub.read().unwrap().include_aux_roi)
    }

    /// Non-blocking broadcast of `ServerMsg::AuxRoi` only to clients with `include_aux_roi == true`.
    pub fn publish_aux_roi(&self, roi: ServerMsg) {
        self.fanout_ordered(|sub| sub.include_aux_roi, &roi);
    }

    /// Non-blocking broadcast of `ServerMsg::GlyphSnapshot` / `ServerMsg::GlyphDelta`
    /// to clients with `include_glyph == true`.
    pub fn publish_glyph(&self, msg: ServerMsg) {
        if matches!(msg, ServerMsg::GlyphSnapshot { .. }) {
            *self.inner.latest_glyph_snapshot.write().unwrap() = Some(msg.clone());
        }
        self.fanout_ordered(|sub| sub.include_glyph, &msg);
    }

    /// Update (or clear with `None`) the cached full `ServerMsg::GlyphSnapshot` replayed
    /// via unicast on `Hello` and when a client enables `include_glyph` via `Subscribe`.
    pub fn set_glyph_snapshot(&self, snapshot: Option<ServerMsg>) {
        *self.inner.latest_glyph_snapshot.write().unwrap() = snapshot;
    }

    /// Non-blocking broadcast of `ServerMsg::Manifest` to all connected clients.
    /// Also caches the latest manifest for targeted unicast replay on `Hello`.
    pub fn publish_manifest(&self, manifest: ServerMsg) {
        *self.inner.latest_manifest.write().unwrap() = Some(manifest.clone());
        self.fanout_ordered(|_| true, &manifest);
    }

    /// Update cached daemon status and broadcast to clients with `include_status == true`.
    pub fn publish_status(&self, mut status: DaemonStatusPayload) {
        status.connected_clients = self.inner.clients.read().unwrap().len();
        *self.inner.latest_status.write().unwrap() = status.clone();
        self.fanout_ordered(|sub| sub.include_status, &ServerMsg::Status(status));
    }

    /// Register an in-process sink that receives `send_to_client(LOCAL_EXTENSION_CLIENT_ID, msg)`
    /// responses directly without going over TCP.
    pub fn register_local_sink(&self) -> mpsc::UnboundedReceiver<ServerMsg> {
        let (tx, rx) = mpsc::unbounded_channel();
        *self.inner.local_sink.lock().unwrap() = Some(tx);
        rx
    }

    /// Register an in-process sink notified whenever an authenticated external client
    /// connects or disconnects.
    pub fn register_lifecycle_sink(&self) -> mpsc::UnboundedReceiver<ClientLifecycleEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        *self.inner.lifecycle_tx.lock().unwrap() = Some(tx);
        rx
    }

    /// Targeted delivery to a single client (used for `QueryResult`, `CallResult`, `CallProgress`,
    /// `CallStreamChunk`, `ExtResp`, `ExtEvent`).
    ///
    /// When `client_id == LOCAL_EXTENSION_CLIENT_ID`, the message is routed directly to the
    /// registered in-process local sink instead of a TCP session.
    pub fn send_to_client(&self, client_id: u64, msg: ServerMsg) -> bool {
        if client_id == LOCAL_EXTENSION_CLIENT_ID {
            let tx = self.inner.local_sink.lock().unwrap().clone();
            return tx.map(|t| t.send(msg).is_ok()).unwrap_or(false);
        }
        let session = {
            let guard = self.inner.clients.read().unwrap();
            guard.get(&client_id).cloned()
        };
        let Some(sess) = session else {
            return false;
        };
        match sess.try_send_ordered(msg) {
            SendOutcome::Sent => true,
            SendOutcome::Full => {
                self.evict_slow_client(&sess, "ordered queue full on targeted send");
                false
            }
            SendOutcome::Closed => false,
        }
    }

    /// Gracefully stop accepting connections, disconnect all clients, and remove `daemon.json`.
    pub fn shutdown(&self) {
        if !self.inner.shutdown_flag.swap(true, Ordering::AcqRel) {
            self.inner.shutdown_notify.notify_waiters();
        }
        let sessions = self.snapshot_sessions();
        for s in sessions {
            s.terminate();
        }
        self.inner.clients.write().unwrap().clear();
        if let Ok(mut g) = self.inner.discovery.lock() {
            if let Some(mut guard) = g.take() {
                guard.cleanup();
            }
        }
    }

    fn snapshot_sessions(&self) -> Vec<Arc<ClientSession>> {
        self.inner.clients.read().unwrap().values().cloned().collect()
    }

    fn fanout_ordered<F>(&self, predicate: F, msg: &ServerMsg)
    where
        F: Fn(&Subscription) -> bool,
    {
        let sessions = self.snapshot_sessions();
        for sess in sessions {
            let want = predicate(&sess.sub.read().unwrap());
            if !want {
                continue;
            }
            if sess.try_send_ordered(msg.clone()) == SendOutcome::Full {
                self.evict_slow_client(&sess, "ordered queue overflow");
            }
        }
    }

    fn evict_slow_client(&self, sess: &Arc<ClientSession>, reason: &str) {
        let removed = self.inner.clients.write().unwrap().remove(&sess.client_id);
        if removed.is_some() {
            self.inner.evicted_slow_clients.fetch_add(1, Ordering::Relaxed);
            warn!(
                client_id = sess.client_id,
                client_name = %sess.client_name,
                reason = reason,
                "evicting stalled IPC client"
            );
        }
        sess.terminate();
    }
}

impl Drop for HubInner {
    fn drop(&mut self) {
        if let Ok(mut g) = self.discovery.lock() {
            if let Some(mut guard) = g.take() {
                guard.cleanup();
            }
        }
    }
}

async fn accept_loop(
    listener: TcpListener,
    inner: Arc<HubInner>,
    inbound_tx: mpsc::Sender<InboundClientRequest>,
    queue_cap: usize,
    hello_timeout: Duration,
    write_timeout: Duration,
) {
    loop {
        if inner.shutdown_flag.load(Ordering::Acquire) {
            break;
        }
        tokio::select! {
            _ = inner.shutdown_notify.notified() => break,
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, peer)) => {
                        let _ = stream.set_nodelay(true);
                        let inner_c = Arc::clone(&inner);
                        let tx_c = inbound_tx.clone();
                        tokio::spawn(async move {
                            handle_connection(
                                stream,
                                peer,
                                inner_c,
                                tx_c,
                                queue_cap,
                                hello_timeout,
                                write_timeout,
                            ).await;
                        });
                    }
                    Err(e) => {
                        warn!(error = %e, "wb-ipc accept error");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }
}

async fn handle_connection(
    stream: TcpStream,
    peer: SocketAddr,
    inner: Arc<HubInner>,
    inbound_tx: mpsc::Sender<InboundClientRequest>,
    queue_cap: usize,
    hello_timeout: Duration,
    write_timeout: Duration,
) {
    let (mut reader, mut writer) = stream.into_split();

    // 1. Mandatory Hello handshake within timeout
    let hello_res = timeout(hello_timeout, read_frame::<_, ClientMsg>(&mut reader)).await;
    let (client_name, sdk_version, defer_initial_replay) = match hello_res {
        Ok(Ok(Some(ClientMsg::Hello {
            token,
            client_name,
            sdk_version,
            defer_initial_replay,
        }))) => {
            if token != inner.token {
                let _ = write_frame(
                    &mut writer,
                    &ServerMsg::HelloAck {
                        ok: false,
                        daemon_version: inner.daemon_version.clone(),
                        error: Some("invalid session token".into()),
                        status: None,
                    },
                )
                .await;
                debug!(%peer, "rejected IPC client with invalid token");
                return;
            }
            (client_name, sdk_version, defer_initial_replay)
        }
        Ok(Ok(Some(_))) => {
            let _ = write_frame(
                &mut writer,
                &ServerMsg::HelloAck {
                    ok: false,
                    daemon_version: inner.daemon_version.clone(),
                    error: Some("first message must be hello".into()),
                    status: None,
                },
            )
            .await;
            return;
        }
        _ => {
            debug!(%peer, "IPC hello handshake timed out or closed");
            return;
        }
    };

    let client_id = inner.next_client_id.fetch_add(1, Ordering::Relaxed);
    let (ordered_tx, mut ordered_rx) = mpsc::channel::<ServerMsg>(queue_cap);
    let initial_sub = if defer_initial_replay {
        Subscription::deferred()
    } else {
        Subscription::default()
    };
    let session = Arc::new(ClientSession {
        client_id,
        client_name: client_name.clone(),
        sdk_version: sdk_version.clone(),
        sub: RwLock::new(initial_sub),
        latest_state: StdMutex::new(None),
        state_notify: Notify::new(),
        ordered_tx,
        initial_manifest_sent: AtomicBool::new(!defer_initial_replay),
        closed: AtomicBool::new(false),
        close_notify: Notify::new(),
    });

    // Register client before sending HelloAck
    inner
        .clients
        .write()
        .unwrap()
        .insert(client_id, Arc::clone(&session));

    let mut cur_status = inner.latest_status.read().unwrap().clone();
    cur_status.connected_clients = inner.clients.read().unwrap().len();
    let ack = ServerMsg::HelloAck {
        ok: true,
        daemon_version: inner.daemon_version.clone(),
        error: None,
        status: Some(cur_status),
    };
    if write_frame(&mut writer, &ack).await.is_err() {
        inner.clients.write().unwrap().remove(&client_id);
        return;
    }

    info!(client_id, client_name = %client_name, %peer, "IPC client connected");

    // Emit Connected lifecycle event outside any lock and arm Drop guard so Disconnected
    // is guaranteed on every exit path (clean close, TCP reset, slow eviction, or shutdown).
    emit_lifecycle(
        &inner,
        ClientLifecycleEvent::Connected {
            client_id,
            client_name: client_name.clone(),
            sdk_version,
        },
    );
    let _disconnect_guard = DisconnectGuard {
        inner: Arc::clone(&inner),
        session: Arc::clone(&session),
    };

    // Unicast cached Manifest, GlyphSnapshot, and filtered StateFrame ONLY to this newly connected client
    // (skipped when `defer_initial_replay` is set, waiting for the client's first `Subscribe`).
    if !defer_initial_replay {
        unicast_initial_snapshots(&inner, &session);
    }

    // 2. Spawn dedicated writer task (drains ordered FIFO + conflated latest_state)
    let sess_w = Arc::clone(&session);
    let inner_w = Arc::clone(&inner);
    let writer_task = tokio::spawn(async move {
        loop {
            let close_fut = sess_w.close_notify.notified();
            tokio::pin!(close_fut);
            close_fut.as_mut().enable();
            if sess_w.closed.load(Ordering::Acquire) {
                break;
            }
            let next_msg: Option<ServerMsg> = tokio::select! {
                _ = &mut close_fut => None,
                _ = sess_w.state_notify.notified() => {
                    sess_w.latest_state.lock().ok().and_then(|mut s| s.take())
                }
                maybe = ordered_rx.recv() => maybe,
            };

            let Some(msg) = next_msg else {
                if sess_w.closed.load(Ordering::Acquire) {
                    break;
                }
                continue;
            };

            match timeout(write_timeout, write_frame(&mut writer, &msg)).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    sess_w.terminate();
                    break;
                }
                Err(_) => {
                    inner_w.evicted_slow_clients.fetch_add(1, Ordering::Relaxed);
                    warn!(client_id = sess_w.client_id, "IPC client write timed out; evicting");
                    sess_w.terminate();
                    break;
                }
            }
        }
    });

    // 3. Reader loop for this connection
    loop {
        let close_fut = session.close_notify.notified();
        tokio::pin!(close_fut);
        close_fut.as_mut().enable();
        if session.closed.load(Ordering::Acquire) || inner.shutdown_flag.load(Ordering::Acquire) {
            break;
        }
        let read_res = tokio::select! {
            _ = &mut close_fut => break,
            res = read_frame::<_, ClientMsg>(&mut reader) => res,
        };
        match read_res {
            Ok(Some(msg)) => match msg {
                ClientMsg::Hello { .. } => {
                    // Duplicate hello ignored
                }
                ClientMsg::Subscribe {
                    namespaces,
                    include_state,
                    include_events,
                    include_streams,
                    include_aux_roi,
                    include_glyph,
                    include_status,
                } => {
                    let new_ns: HashSet<String> = namespaces.into_iter().collect();
                    let (replay_state, replay_glyph) = {
                        let mut sub = session.sub.write().unwrap();
                        let state_changed = include_state
                            && (!sub.include_state || sub.namespaces != new_ns);
                        let glyph_enabled = include_glyph && !sub.include_glyph;
                        sub.namespaces = new_ns;
                        sub.include_state = include_state;
                        sub.include_events = include_events;
                        sub.include_streams = include_streams;
                        sub.include_aux_roi = include_aux_roi;
                        sub.include_glyph = include_glyph;
                        sub.include_status = include_status;
                        (state_changed, glyph_enabled)
                    };
                    let want_low_level =
                        include_state || include_events || include_streams || include_glyph;
                    if want_low_level && !session.initial_manifest_sent.swap(true, Ordering::AcqRel)
                    {
                        unicast_cached_manifest(&inner, &session);
                    }
                    if replay_glyph {
                        unicast_cached_glyph(&inner, &session);
                    }
                    if replay_state {
                        unicast_cached_state(&inner, &session);
                    }
                }
                ClientMsg::Ping { seq } => {
                    if sess_send_pong(&session, seq) != SendOutcome::Sent {
                        session.terminate();
                        break;
                    }
                }
                req @ (ClientMsg::Query { .. }
                | ClientMsg::Call { .. }
                | ClientMsg::Control { .. }
                | ClientMsg::PressKey { .. }
                | ClientMsg::Ext { .. }) => {
                    if inbound_tx
                        .send(InboundClientRequest {
                            client_id,
                            msg: req,
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            },
            Ok(None) | Err(_) => break,
        }
    }

    // 4. Clean disconnect (DisconnectGuard removes from map & emits Disconnected on drop)
    session.terminate();
    let _ = writer_task.await;
    drop(_disconnect_guard);
    debug!(client_id, "IPC client disconnected");
}

struct DisconnectGuard {
    inner: Arc<HubInner>,
    session: Arc<ClientSession>,
}

impl Drop for DisconnectGuard {
    fn drop(&mut self) {
        self.session.terminate();
        {
            let mut clients = self.inner.clients.write().unwrap();
            clients.remove(&self.session.client_id);
        }
        emit_lifecycle(
            &self.inner,
            ClientLifecycleEvent::Disconnected {
                client_id: self.session.client_id,
            },
        );
    }
}

fn emit_lifecycle(inner: &HubInner, ev: ClientLifecycleEvent) {
    let tx = inner.lifecycle_tx.lock().unwrap().clone();
    if let Some(tx) = tx {
        let _ = tx.send(ev);
    }
}

fn unicast_cached_manifest(inner: &HubInner, session: &ClientSession) {
    let maybe_manifest = inner.latest_manifest.read().unwrap().clone();
    if let Some(manifest) = maybe_manifest {
        let _ = session.try_send_ordered(manifest);
    }
}

fn unicast_cached_state(inner: &HubInner, session: &ClientSession) {
    let maybe_sf = inner.latest_state_frame.read().unwrap().clone();
    if let Some(sf) = maybe_sf {
        let filtered = session.sub.read().unwrap().filter_state_frame(&sf);
        if let Some(msg) = filtered {
            session.push_state(msg);
        }
    }
}

fn unicast_cached_glyph(inner: &HubInner, session: &ClientSession) {
    if !session.sub.read().unwrap().include_glyph {
        return;
    }
    let maybe_glyph = inner.latest_glyph_snapshot.read().unwrap().clone();
    if let Some(snap) = maybe_glyph {
        let _ = session.try_send_ordered(snap);
    }
}

fn unicast_initial_snapshots(inner: &HubInner, session: &ClientSession) {
    let maybe_manifest = inner.latest_manifest.read().unwrap().clone();
    if let Some(manifest) = maybe_manifest {
        let _ = session.try_send_ordered(manifest);
    }
    unicast_cached_glyph(inner, session);
    unicast_cached_state(inner, session);
}

fn sess_send_pong(session: &ClientSession, seq: u64) -> SendOutcome {
    session.try_send_ordered(ServerMsg::Pong { seq })
}
