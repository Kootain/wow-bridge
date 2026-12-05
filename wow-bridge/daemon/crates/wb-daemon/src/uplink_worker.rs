use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tokio::sync::mpsc as tokio_mpsc;
use tracing::debug;
use wb_types::capture::Region;
use wb_types::input::{ClickTarget, KeyPressSpec, UplinkInjector, UplinkMode};
use wb_types::proto::ResponseStatus;
use wb_types::{WbError, WbResult};

use crate::optical::OpticalTelemetry;

const FOCUS_TIMEOUT: Duration = Duration::from_millis(1500);
const KILL_SWITCH_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Lock-free live safety gate shared between the optical capture loop and the dedicated
/// [`UplinkWorker`] OS thread.
///
/// Because every field is updated live on every capture tick (and on Windows also cross-checked
/// directly against `GetForegroundWindow()`), `wb-input`'s per-chunk `check_ready()` callback
/// immediately observes focus loss, mode changes, pause, or shutdown mid-typing.
pub struct LiveUplinkGate {
    focus_on_command: AtomicBool,
    // Only the serialized input worker can have an activation outstanding.
    pending_focus: Mutex<Option<(Instant, std_mpsc::SyncSender<bool>)>>,
    interactive: AtomicBool,
    paused: AtomicBool,
    foreground_ok: AtomicBool,
    beacon_locked: AtomicBool,
    chat_open: AtomicBool,
    shutdown: AtomicBool,
    kill_switch_pressed: AtomicBool,
    queue_depth: AtomicUsize,
    client_rect: RwLock<Option<Region>>,
    expected_window_title: String,
    native_foreground_probe: bool,
}

impl LiveUplinkGate {
    pub fn new(
        initial_mode: UplinkMode,
        expected_window_title: String,
        native_foreground_probe: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            focus_on_command: AtomicBool::new(false),
            pending_focus: Mutex::new(None),
            interactive: AtomicBool::new(initial_mode == UplinkMode::Interactive),
            paused: AtomicBool::new(false),
            foreground_ok: AtomicBool::new(false),
            beacon_locked: AtomicBool::new(false),
            chat_open: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            kill_switch_pressed: AtomicBool::new(false),
            queue_depth: AtomicUsize::new(0),
            client_rect: RwLock::new(None),
            expected_window_title,
            native_foreground_probe,
        })
    }

    pub fn set_focus_on_command(&self, enabled: bool) {
        self.focus_on_command.store(enabled, Ordering::Release);
    }

    pub fn focus_on_command(&self) -> bool {
        self.focus_on_command.load(Ordering::Acquire)
    }

    pub(super) fn may_request_focus(&self) -> bool {
        self.focus_on_command()
            && self.mode() == UplinkMode::Interactive
            && !self.paused.load(Ordering::Acquire)
            && !self.shutdown.load(Ordering::Acquire)
            && !self.is_kill_switch_pressed()
            && self.optical_chat_open() != Some(true)
    }

    // Run on the capture thread so the OS receives the same window the decoder tracks.
    pub fn service_focus_request(&self, activate: impl FnOnce() -> bool) {
        if !self.focus_on_command() {
            return;
        }
        let request = self.pending_focus.lock().unwrap().take();
        if let Some((deadline, reply)) = request {
            let accepted = Instant::now() < deadline && self.may_request_focus() && activate();
            let _ = reply.try_send(accepted);
        }
    }

    // Called once per incoming game command. Per-chunk checks and continuations
    // only observe focus, so switching apps mid-command immediately stops input.
    fn prepare_command(&self, deadline: Instant, kill_pressed: impl Fn() -> bool) -> WbResult<()> {
        if !self.may_request_focus() || kill_pressed() || self.check_ready_for_typing(true) {
            return Ok(());
        }
        let (reply, result) = std_mpsc::sync_channel(1);
        *self.pending_focus.lock().unwrap() = Some((deadline, reply));
        let mut accepted = false;
        while Instant::now() < deadline && self.may_request_focus() && !kill_pressed() {
            if !accepted {
                match result.try_recv() {
                    Ok(true) => accepted = true,
                    Ok(false) | Err(std_mpsc::TryRecvError::Disconnected) => break,
                    Err(std_mpsc::TryRecvError::Empty) => {}
                }
            }
            if accepted && self.check_ready_for_typing(true) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.pending_focus.lock().unwrap().take();
        Err(WbError::UplinkAborted(
            "WoW did not become ready in the foreground".into(),
        ))
    }

    pub fn set_mode(&self, mode: UplinkMode) {
        self.interactive
            .store(mode == UplinkMode::Interactive, Ordering::Release);
    }

    pub fn mode(&self) -> UplinkMode {
        if self.interactive.load(Ordering::Acquire) {
            UplinkMode::Interactive
        } else {
            UplinkMode::ReadOnly
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    pub fn set_shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
    }

    pub fn update_telemetry(&self, tel: &OpticalTelemetry) {
        self.foreground_ok
            .store(tel.foreground_ok, Ordering::Release);
        self.beacon_locked.store(
            tel.lock_state == wb_types::tray::LockState::Locked,
            Ordering::Release,
        );
        self.chat_open.store(tel.chat_open, Ordering::Release);
        if let Ok(mut guard) = self.client_rect.write() {
            *guard = tel.client_rect;
        }
    }

    /// Live optical `CHAT_OPEN` state when the Control Beacon is locked (`None` when unlocked).
    pub fn optical_chat_open(&self) -> Option<bool> {
        if self.beacon_locked.load(Ordering::Acquire) {
            Some(self.chat_open.load(Ordering::Acquire))
        } else {
            None
        }
    }

    pub fn set_foreground_ok(&self, fg: bool) {
        self.foreground_ok.store(fg, Ordering::Release);
    }

    pub fn set_beacon_locked(&self, locked: bool) {
        self.beacon_locked.store(locked, Ordering::Release);
    }

    pub fn client_rect(&self) -> Option<Region> {
        self.client_rect.read().ok().and_then(|g| *g)
    }

    pub fn queue_depth(&self) -> usize {
        self.queue_depth.load(Ordering::Acquire)
    }

    pub fn is_kill_switch_pressed(&self) -> bool {
        self.kill_switch_pressed.load(Ordering::Acquire)
    }

    /// Live readiness check evaluated before opening chat (`before_open = true`) and before
    /// every <= 8 char chunk + final Enter (`before_open = false`).
    pub fn check_ready_for_typing(&self, before_open: bool) -> bool {
        if !self.interactive.load(Ordering::Acquire)
            || self.paused.load(Ordering::Acquire)
            || self.shutdown.load(Ordering::Acquire)
            || !self.foreground_ok.load(Ordering::Acquire)
        {
            return false;
        }
        if before_open
            && (self.chat_open.load(Ordering::Acquire) || !self.beacon_locked.load(Ordering::Acquire))
        {
            return false;
        }
        if self.native_foreground_probe && !live_os_foreground_matches(&self.expected_window_title)
        {
            return false;
        }
        true
    }

    /// Live readiness check evaluated before moving cursor and immediately before pressing mouse button.
    pub fn check_ready_for_click(&self) -> bool {
        if !self.interactive.load(Ordering::Acquire)
            || self.paused.load(Ordering::Acquire)
            || self.shutdown.load(Ordering::Acquire)
            || !self.foreground_ok.load(Ordering::Acquire)
            || !self.beacon_locked.load(Ordering::Acquire)
            || self.client_rect().is_none()
        {
            return false;
        }
        if self.native_foreground_probe && !live_os_foreground_matches(&self.expected_window_title)
        {
            return false;
        }
        true
    }

    /// Strict readiness check for physical game-window key presses (`PressKey`):
    /// requires Interactive mode, not paused/shutting down, live WoW foreground,
    /// Control Beacon locked, AND WoW chat box closed (`chat_open == false`).
    pub fn check_ready_for_key(&self) -> Result<(), (ResponseStatus, &'static str)> {
        self.check_key_state(false)
    }

    pub fn check_key_admission(&self) -> Result<(), (ResponseStatus, &'static str)> {
        self.check_key_state(self.may_request_focus())
    }

    fn check_key_state(&self, allow_focus: bool) -> Result<(), (ResponseStatus, &'static str)> {
        if !self.interactive.load(Ordering::Acquire) {
            return Err((ResponseStatus::UplinkDisabled, "daemon is in ReadOnly mode"));
        }
        if self.paused.load(Ordering::Acquire) {
            return Err((ResponseStatus::Rejected, "daemon is paused"));
        }
        if self.shutdown.load(Ordering::Acquire) {
            return Err((ResponseStatus::Failed, "daemon is shutting down"));
        }
        if !allow_focus && (!self.foreground_ok.load(Ordering::Acquire)
            || (self.native_foreground_probe
                && !live_os_foreground_matches(&self.expected_window_title)))
        {
            return Err((ResponseStatus::Rejected, "WoW window is not in foreground"));
        }
        if !allow_focus && !self.beacon_locked.load(Ordering::Acquire) {
            return Err((
                ResponseStatus::Rejected,
                "Control Beacon is not locked (cannot verify CHAT_OPEN)",
            ));
        }
        if self.chat_open.load(Ordering::Acquire) {
            return Err((
                ResponseStatus::Busy,
                "WoW chat box is open; key press blocked for safety",
            ));
        }
        Ok(())
    }
}

/// Identifies which pending RPC (or maintenance action) owns an uplink worker job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Query,
    Call,
    Sack,
    SyncManifest,
    HardwareClick,
    KeyPress,
}

/// Result delivered asynchronously from [`UplinkWorker`] back into `run_daemon`.
#[derive(Debug)]
pub struct WorkerOutcome {
    pub call_id: u16,
    pub kind: JobKind,
    pub result: WbResult<()>,
    pub status_override: Option<ResponseStatus>,
    pub inject_ms: f32,
}

enum WorkerJob {
    SendLines {
        call_id: u16,
        kind: JobKind,
        lines: Vec<String>,
        incoming_command: bool,
    },
    Click {
        call_id: u16,
        target: ClickTarget,
    },
    PressKey {
        call_id: u16,
        spec: KeyPressSpec,
        deadline: Instant,
    },
    ReleaseAll,
    Shutdown,
}

/// Dedicated OS worker thread owning `Box<dyn UplinkInjector>` so keyboard/mouse sleep timing
/// NEVER blocks the optical capture or IPC event loops.
pub struct UplinkWorker {
    tx: std_mpsc::Sender<WorkerJob>,
    gate: Arc<LiveUplinkGate>,
    handle: Option<JoinHandle<()>>,
}

impl UplinkWorker {
    pub fn spawn(
        mut injector: Box<dyn UplinkInjector>,
        gate: Arc<LiveUplinkGate>,
    ) -> (Self, tokio_mpsc::UnboundedReceiver<WorkerOutcome>) {
        let (job_tx, job_rx) = std_mpsc::channel::<WorkerJob>();
        let (out_tx, out_rx) = tokio_mpsc::unbounded_channel::<WorkerOutcome>();
        let worker_gate = Arc::clone(&gate);

        let handle = std::thread::Builder::new()
            .name("wb-uplink-worker".into())
            .spawn(move || loop {
                // Keep kill-switch state fresh even when idle.
                let ks = injector.is_kill_switch_pressed();
                worker_gate
                    .kill_switch_pressed
                    .store(ks, Ordering::Release);

                let job = match job_rx.recv_timeout(KILL_SWITCH_POLL_INTERVAL) {
                    Ok(j) => j,
                    Err(std_mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
                };

                match job {
                    WorkerJob::SendLines {
                        call_id,
                        kind,
                        lines,
                        incoming_command,
                    } => {
                        let t0 = Instant::now();
                        let ready = if incoming_command {
                            worker_gate.prepare_command(t0 + FOCUS_TIMEOUT, || {
                                injector.is_kill_switch_pressed()
                            })
                        } else {
                            Ok(())
                        };
                        let res = ready
                            .and_then(|()| execute_lines(injector.as_mut(), &worker_gate, &lines));
                        let inject_ms = t0.elapsed().as_secs_f32() * 1000.0;
                        worker_gate.queue_depth.fetch_sub(1, Ordering::AcqRel);
                        let _ = out_tx.send(WorkerOutcome {
                            call_id,
                            kind,
                            result: res,
                            status_override: None,
                            inject_ms,
                        });
                    }
                    WorkerJob::Click { call_id, target } => {
                        let t0 = Instant::now();
                        let res = execute_click(injector.as_mut(), &worker_gate, target);
                        let inject_ms = t0.elapsed().as_secs_f32() * 1000.0;
                        worker_gate.queue_depth.fetch_sub(1, Ordering::AcqRel);
                        let _ = out_tx.send(WorkerOutcome {
                            call_id,
                            kind: JobKind::HardwareClick,
                            result: res,
                            status_override: None,
                            inject_ms,
                        });
                    }
                    WorkerJob::PressKey {
                        call_id,
                        spec,
                        deadline,
                    } => {
                        let t0 = Instant::now();
                        let (res, status_override) =
                            execute_key(injector.as_mut(), &worker_gate, &spec, deadline);
                        let inject_ms = t0.elapsed().as_secs_f32() * 1000.0;
                        worker_gate.queue_depth.fetch_sub(1, Ordering::AcqRel);
                        let _ = out_tx.send(WorkerOutcome {
                            call_id,
                            kind: JobKind::KeyPress,
                            result: res,
                            status_override,
                            inject_ms,
                        });
                    }
                    WorkerJob::ReleaseAll => {
                        injector.release_all();
                    }
                    WorkerJob::Shutdown => {
                        injector.release_all();
                        debug!("wb-uplink-worker exiting cleanly");
                        break;
                    }
                }
            })
            .expect("spawn wb-uplink-worker thread");

        (
            Self {
                tx: job_tx,
                gate,
                handle: Some(handle),
            },
            out_rx,
        )
    }

    pub fn enqueue_lines(
        &self,
        call_id: u16,
        kind: JobKind,
        lines: Vec<String>,
        incoming_command: bool,
    ) -> WbResult<()> {
        self.gate.queue_depth.fetch_add(1, Ordering::AcqRel);
        if self
            .tx
            .send(WorkerJob::SendLines {
                call_id,
                kind,
                lines,
                incoming_command,
            })
            .is_err()
        {
            self.gate.queue_depth.fetch_sub(1, Ordering::AcqRel);
            return Err(WbError::UplinkAborted("uplink worker stopped".into()));
        }
        Ok(())
    }

    pub fn enqueue_click(&self, call_id: u16, target: ClickTarget) -> WbResult<()> {
        self.gate.queue_depth.fetch_add(1, Ordering::AcqRel);
        if self.tx.send(WorkerJob::Click { call_id, target }).is_err() {
            self.gate.queue_depth.fetch_sub(1, Ordering::AcqRel);
            return Err(WbError::UplinkAborted("uplink worker stopped".into()));
        }
        Ok(())
    }

    pub fn enqueue_key(
        &self,
        call_id: u16,
        spec: KeyPressSpec,
        deadline: Instant,
    ) -> WbResult<()> {
        self.gate.queue_depth.fetch_add(1, Ordering::AcqRel);
        if self
            .tx
            .send(WorkerJob::PressKey {
                call_id,
                spec,
                deadline,
            })
            .is_err()
        {
            self.gate.queue_depth.fetch_sub(1, Ordering::AcqRel);
            return Err(WbError::UplinkAborted("uplink worker stopped".into()));
        }
        Ok(())
    }

    pub fn release_all(&self) {
        let _ = self.tx.send(WorkerJob::ReleaseAll);
    }

    pub fn shutdown(&mut self) {
        self.gate.set_shutdown();
        let _ = self.tx.send(WorkerJob::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for UplinkWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn execute_lines(
    injector: &mut dyn UplinkInjector,
    gate: &LiveUplinkGate,
    lines: &[String],
) -> WbResult<()> {
    for line in lines {
        if gate.mode() != UplinkMode::Interactive {
            return Err(WbError::UplinkDisabled);
        }
        let mut first_check = true;
        injector.send_command_line(line, &mut || {
            let before_open = first_check;
            first_check = false;
            gate.check_ready_for_typing(before_open)
        })?;
    }
    Ok(())
}

fn execute_click(
    injector: &mut dyn UplinkInjector,
    gate: &LiveUplinkGate,
    target: ClickTarget,
) -> WbResult<()> {
    if gate.mode() != UplinkMode::Interactive {
        return Err(WbError::UplinkDisabled);
    }
    injector.click_client_ratio(target, &mut || gate.check_ready_for_click())
}

fn execute_key(
    injector: &mut dyn UplinkInjector,
    gate: &LiveUplinkGate,
    spec: &KeyPressSpec,
    deadline: Instant,
) -> (WbResult<()>, Option<ResponseStatus>) {
    let ready = gate.prepare_command(deadline.min(Instant::now() + FOCUS_TIMEOUT), || {
        injector.is_kill_switch_pressed()
    });
    if Instant::now() >= deadline {
        return (
            Err(WbError::UplinkAborted(
                "key press TTL expired before input".into(),
            )),
            Some(ResponseStatus::Expired),
        );
    }
    if let Err(error) = ready {
        return (Err(error), Some(ResponseStatus::Rejected));
    }
    if let Err((status, reason)) = gate.check_ready_for_key() {
        return (Err(WbError::UplinkAborted(reason.into())), Some(status));
    }
    let res = injector.press_key(spec, &mut || gate.check_ready_for_key().is_ok());
    (res, None)
}

/// Real-time OS foreground window title probe (~1µs on Windows).
#[cfg(target_os = "windows")]
fn live_os_foreground_matches(expected_title: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowTextW};

    if expected_title.is_empty() {
        return true;
    }
    // SAFETY: Read-only Win32 foreground window title check.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return false;
        }
        let mut buf = [0u16; 256];
        let len = GetWindowTextW(hwnd, &mut buf);
        if len <= 0 {
            return false;
        }
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        let title_lower = title.to_lowercase();
        let ok = expected_title
            .split('|')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .any(|needle| title_lower.contains(&needle));
        if !ok {
            tracing::warn!(
                foreground_title = %title,
                expected = %expected_title,
                "live Win32 foreground probe detected focus shift; aborting uplink"
            );
        }
        ok
    }
}

#[cfg(target_os = "macos")]
fn live_os_foreground_matches(_expected_title: &str) -> bool {
    wb_capture::macos::wow_is_frontmost()
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn live_os_foreground_matches(_expected_title: &str) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct SlowCountingInjector {
        chunks_typed: Arc<AtomicUsize>,
        chunk_sleep: Duration,
    }

    impl UplinkInjector for SlowCountingInjector {
        fn injector_name(&self) -> &'static str {
            "slow-test"
        }

        fn send_command_line(
            &mut self,
            line: &str,
            check_ready: &mut dyn FnMut() -> bool,
        ) -> WbResult<()> {
            if !check_ready() {
                return Err(WbError::UplinkAborted("not ready at open".into()));
            }
            for chunk in wb_input::split_chunks(line, 8) {
                if !check_ready() {
                    return Err(WbError::UplinkAborted("lost focus mid-flight".into()));
                }
                let _ = chunk;
                self.chunks_typed.fetch_add(1, Ordering::AcqRel);
                std::thread::sleep(self.chunk_sleep);
            }
            if !check_ready() {
                return Err(WbError::UplinkAborted("lost focus before submit".into()));
            }
            Ok(())
        }

        fn click_client_ratio(
            &mut self,
            _target: ClickTarget,
            _check_ready: &mut dyn FnMut() -> bool,
        ) -> WbResult<()> {
            Ok(())
        }

        fn press_key(
            &mut self,
            _spec: &KeyPressSpec,
            _check_ready: &mut dyn FnMut() -> bool,
        ) -> WbResult<()> {
            Ok(())
        }

        fn is_kill_switch_pressed(&self) -> bool {
            false
        }

        fn release_all(&mut self) {}
    }

    #[tokio::test]
    async fn only_incoming_commands_request_focus_and_wait_for_confirmation() {
        let gate = LiveUplinkGate::new(UplinkMode::Interactive, String::new(), false);
        gate.set_beacon_locked(true);
        let typed = Arc::new(AtomicUsize::new(0));
        let injector = SlowCountingInjector {
            chunks_typed: typed.clone(),
            chunk_sleep: Duration::ZERO,
        };
        let (mut worker, mut outcomes) = UplinkWorker::spawn(Box::new(injector), gate.clone());
        let line = || vec!["/wb9 test".to_owned()];
        // Neither an ordinary command with the default setting nor a recovery
        // packet with the setting enabled can activate the background game.
        for (enabled, incoming) in [(false, true), (true, false)] {
            gate.set_focus_on_command(enabled);
            worker
                .enqueue_lines(1, JobKind::Query, line(), incoming)
                .unwrap();
            assert!(outcomes.recv().await.unwrap().result.is_err());
            gate.service_focus_request(|| panic!("unexpected activation"));
        }

        for accept in [false, true] {
            worker
                .enqueue_lines(2, JobKind::Call, line(), true)
                .unwrap();
            tokio::time::timeout(Duration::from_secs(1), async {
                let mut requested = false;
                while !requested {
                    gate.service_focus_request(|| {
                        requested = true;
                        accept
                    });
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(typed.load(Ordering::Acquire), 0);
            if accept {
                assert!(outcomes.try_recv().is_err());
                gate.set_foreground_ok(true);
            }
            assert_eq!(outcomes.recv().await.unwrap().result.is_ok(), accept);
        }
        assert!(typed.load(Ordering::Acquire) > 0);
        worker.shutdown();
    }

    #[tokio::test]
    async fn live_gate_aborts_mid_flight_when_focus_drops_on_worker_thread() {
        let gate = LiveUplinkGate::new(UplinkMode::Interactive, String::new(), false);
        gate.set_foreground_ok(true);
        gate.set_beacon_locked(true);

        let typed = Arc::new(AtomicUsize::new(0));
        let inj = Box::new(SlowCountingInjector {
            chunks_typed: Arc::clone(&typed),
            chunk_sleep: Duration::from_millis(25),
        });
        let (mut worker, mut out_rx) = UplinkWorker::spawn(inj, Arc::clone(&gate));

        // 40 chars -> 5 chunks * 25ms = 125ms if uninterrupted.
        let line = "/wb9 q 1 demo:bag.free ~ #1234567890abcd".to_string();
        worker
            .enqueue_lines(7, JobKind::Query, vec![line], true)
            .expect("enqueue");

        gate.set_focus_on_command(true);
        // Wait ~35ms (1-2 chunks typed), then simulate Alt+Tab focus loss live!
        tokio::time::sleep(Duration::from_millis(35)).await;
        gate.set_foreground_ok(false);

        let outcome = tokio::time::timeout(Duration::from_secs(2), out_rx.recv())
            .await
            .expect("worker response timeout")
            .expect("worker outcome");
        assert_eq!(outcome.call_id, 7);
        assert!(
            matches!(outcome.result, Err(WbError::UplinkAborted(_))),
            "mid-flight focus loss MUST abort worker job, got {:?}",
            outcome.result
        );
        let chunks = typed.load(Ordering::Acquire);
        assert!(
            (1..5).contains(&chunks),
            "expected partial abort after 1..4 chunks, got {chunks}"
        );
        worker.shutdown();
    }

    #[tokio::test]
    async fn press_key_expires_when_queued_behind_slow_command_and_blocks_in_chat() {
        let gate = LiveUplinkGate::new(UplinkMode::Interactive, String::new(), false);
        gate.set_foreground_ok(true);
        gate.set_beacon_locked(true);

        // 1. chat_open == true MUST be rejected with ResponseStatus::Busy
        gate.chat_open.store(true, Ordering::Release);
        assert_eq!(gate.check_ready_for_key().unwrap_err().0, ResponseStatus::Busy);
        gate.chat_open.store(false, Ordering::Release);
        assert!(gate.check_ready_for_key().is_ok());

        // 2. Key queued behind a slow /wb9 command with short TTL MUST expire with ResponseStatus::Expired
        let typed = Arc::new(AtomicUsize::new(0));
        let inj = Box::new(SlowCountingInjector {
            chunks_typed: Arc::clone(&typed),
            chunk_sleep: Duration::from_millis(25),
        });
        let (mut worker, mut out_rx) = UplinkWorker::spawn(inj, Arc::clone(&gate));

        // 40 chars -> ~125ms on worker
        let line = "/wb9 q 1 demo:bag.free ~ #1234567890abcd".to_string();
        worker
            .enqueue_lines(1, JobKind::Query, vec![line], true)
            .expect("enqueue slow line");
        worker
            .enqueue_key(
                2,
                KeyPressSpec {
                    key: "1".into(),
                    modifiers: vec![],
                    hold_ms: 20,
                },
                Instant::now() + Duration::from_millis(30),
            )
            .expect("enqueue short-ttl key");

        let first = tokio::time::timeout(Duration::from_secs(2), out_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.call_id, 1);
        assert!(first.result.is_ok());

        let second = tokio::time::timeout(Duration::from_secs(2), out_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.call_id, 2);
        assert_eq!(second.kind, JobKind::KeyPress);
        assert_eq!(second.status_override, Some(ResponseStatus::Expired));
        assert!(second.result.is_err());

        worker.shutdown();
    }
}
