use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use wb_types::capture::Region;
use wb_types::input::{ClickTarget, KeyModifier, KeyPressSpec, UplinkInjector};
use wb_types::{WbError, WbResult};

use crate::driver::{
    ChatStateProbe, ClipboardStage, InputMethod, InputTiming, LowLevelInput, SafeInjector,
};
use crate::validate::PhysicalKey;

/// Low-level event recorded by [`MockInjector`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockEvent {
    PressEnter,
    PressEscape,
    TypeChunk(String),
    StageClipboard(String),
    PressPaste,
    RestoreClipboard(Option<String>),
    MoveCursor { x: i32, y: i32 },
    MouseLeftDown,
    MouseLeftUp,
    ModifierDown(KeyModifier),
    ModifierUp(KeyModifier),
    KeyDown(String),
    KeyUp(String),
    ReleaseAll,
}

struct MockClipboardGuard {
    clipboard: Arc<Mutex<Option<String>>>,
    events: Arc<Mutex<Vec<MockEvent>>>,
    staged: String,
    backup: Option<String>,
}

impl Drop for MockClipboardGuard {
    fn drop(&mut self) {
        if let Ok(mut clip) = self.clipboard.lock() {
            if clip.as_deref() == Some(self.staged.as_str()) {
                *clip = self.backup.clone();
                if let Ok(mut evs) = self.events.lock() {
                    evs.push(MockEvent::RestoreClipboard(self.backup.clone()));
                }
            }
        }
    }
}

struct MockDriver {
    events: Arc<Mutex<Vec<MockEvent>>>,
    clipboard: Arc<Mutex<Option<String>>>,
    clipboard_rich_content: bool,
    completed_commands: Vec<String>,
    completed_clicks: Vec<ClickTarget>,
    completed_keys: Vec<KeyPressSpec>,
    kill_switch: Arc<AtomicBool>,
    kill_switch_on_chunk: Option<usize>,
    client_rect: Region,
    permission_denied: Option<String>,
}

impl Default for MockDriver {
    fn default() -> Self {
        Self {
            events: Arc::new(Mutex::new(Vec::new())),
            clipboard: Arc::new(Mutex::new(None)),
            clipboard_rich_content: false,
            completed_commands: Vec::new(),
            completed_clicks: Vec::new(),
            completed_keys: Vec::new(),
            kill_switch: Arc::new(AtomicBool::new(false)),
            kill_switch_on_chunk: None,
            client_rect: Region {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            permission_denied: None,
        }
    }
}

impl LowLevelInput for MockDriver {
    fn driver_name(&self) -> &'static str {
        "mock"
    }

    fn preflight_check(&self) -> WbResult<()> {
        if let Some(reason) = &self.permission_denied {
            return Err(WbError::PermissionDenied(reason.clone()));
        }
        Ok(())
    }

    fn is_kill_switch_pressed(&self) -> bool {
        self.kill_switch.load(Ordering::Acquire)
    }

    fn current_foreground_client_rect(&self) -> WbResult<Region> {
        Ok(self.client_rect)
    }

    fn press_enter(&mut self) -> WbResult<()> {
        self.events.lock().unwrap().push(MockEvent::PressEnter);
        Ok(())
    }

    fn press_escape(&mut self) -> WbResult<()> {
        self.events.lock().unwrap().push(MockEvent::PressEscape);
        Ok(())
    }

    fn type_unicode_chunk(&mut self, chunk: &str) -> WbResult<()> {
        self.events
            .lock()
            .unwrap()
            .push(MockEvent::TypeChunk(chunk.to_string()));
        Ok(())
    }

    fn stage_clipboard(&mut self, text: &str) -> ClipboardStage {
        if self.clipboard_rich_content {
            return ClipboardStage::FallbackToUnicode("mock rich clipboard");
        }
        let backup = self.clipboard.lock().unwrap().clone();
        *self.clipboard.lock().unwrap() = Some(text.to_string());
        self.events
            .lock()
            .unwrap()
            .push(MockEvent::StageClipboard(text.to_string()));
        ClipboardStage::Staged(Box::new(MockClipboardGuard {
            clipboard: Arc::clone(&self.clipboard),
            events: Arc::clone(&self.events),
            staged: text.to_string(),
            backup,
        }))
    }

    fn press_paste(&mut self) -> WbResult<()> {
        self.events.lock().unwrap().push(MockEvent::PressPaste);
        Ok(())
    }

    fn move_cursor(&mut self, x: i32, y: i32) -> WbResult<()> {
        self.events
            .lock()
            .unwrap()
            .push(MockEvent::MoveCursor { x, y });
        Ok(())
    }

    fn mouse_left_down(&mut self) -> WbResult<()> {
        self.events.lock().unwrap().push(MockEvent::MouseLeftDown);
        Ok(())
    }

    fn mouse_left_up(&mut self) -> WbResult<()> {
        self.events.lock().unwrap().push(MockEvent::MouseLeftUp);
        Ok(())
    }

    fn modifier_down(&mut self, modifier: KeyModifier) -> WbResult<()> {
        self.events.lock().unwrap().push(MockEvent::ModifierDown(modifier));
        Ok(())
    }

    fn modifier_up(&mut self, modifier: KeyModifier) -> WbResult<()> {
        self.events.lock().unwrap().push(MockEvent::ModifierUp(modifier));
        Ok(())
    }

    fn key_down(&mut self, key: PhysicalKey) -> WbResult<()> {
        self.events
            .lock()
            .unwrap()
            .push(MockEvent::KeyDown(key.canonical.to_string()));
        Ok(())
    }

    fn key_up(&mut self, key: PhysicalKey) -> WbResult<()> {
        self.events
            .lock()
            .unwrap()
            .push(MockEvent::KeyUp(key.canonical.to_string()));
        Ok(())
    }

    fn release_all_inputs(&mut self) {
        self.events.lock().unwrap().push(MockEvent::ReleaseAll);
    }

    fn on_before_chunk(&mut self, chunk_index: usize) {
        if self.kill_switch_on_chunk == Some(chunk_index) {
            self.kill_switch.store(true, Ordering::Release);
        }
    }

    fn on_command_completed(&mut self, line: &str) {
        self.completed_commands.push(line.to_string());
    }

    fn on_click_completed(&mut self, target: ClickTarget) {
        self.completed_clicks.push(target);
    }

    fn on_key_completed(&mut self, spec: &KeyPressSpec) {
        self.completed_keys.push(spec.clone());
    }
}

/// Deterministic offline injector for unit tests and `--capture synthetic` E2E runs.
///
/// Shares the exact [`SafeInjector`] safety state machine with the Windows and macOS drivers.
pub struct MockInjector {
    inner: SafeInjector<MockDriver>,
}

impl Default for MockInjector {
    fn default() -> Self {
        Self::new()
    }
}

impl MockInjector {
    pub fn new() -> Self {
        Self {
            inner: SafeInjector::new(MockDriver::default(), InputTiming::instant())
                .with_method(InputMethod::Unicode),
        }
    }

    pub fn with_method(mut self, method: InputMethod) -> Self {
        self.inner.set_method(method);
        self
    }

    pub fn with_chat_probe(mut self, probe: Option<ChatStateProbe>) -> Self {
        self.inner.set_chat_probe(probe);
        self
    }

    pub fn with_client_rect(mut self, rect: Region) -> Self {
        self.set_client_rect(rect);
        self
    }

    pub fn set_client_rect(&mut self, rect: Region) {
        self.inner.driver_mut().client_rect = rect;
    }

    pub fn set_clipboard_text(&mut self, text: Option<String>) {
        *self.inner.driver().clipboard.lock().unwrap() = text;
    }

    pub fn clipboard_text(&self) -> Option<String> {
        self.inner.driver().clipboard.lock().unwrap().clone()
    }

    pub fn set_clipboard_rich_content(&mut self, rich: bool) {
        self.inner.driver_mut().clipboard_rich_content = rich;
    }

    pub fn set_kill_switch(&mut self, pressed: bool) {
        self.inner
            .driver()
            .kill_switch
            .store(pressed, Ordering::Release);
    }

    /// Shareable handle allowing tests or background tasks to toggle the simulated kill switch.
    pub fn kill_switch_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.inner.driver().kill_switch)
    }

    /// Arm the simulated kill switch to fire right before typing chunk `chunk_index`.
    pub fn arm_kill_switch_on_chunk(&mut self, chunk_index: Option<usize>) {
        self.inner.driver_mut().kill_switch_on_chunk = chunk_index;
    }

    /// Simulate missing OS permission (e.g., macOS Accessibility denied).
    pub fn set_permission_denied(&mut self, reason: Option<String>) {
        self.inner.driver_mut().permission_denied = reason;
    }

    pub fn events(&self) -> Vec<MockEvent> {
        self.inner.driver().events.lock().unwrap().clone()
    }

    pub fn completed_commands(&self) -> &[String] {
        &self.inner.driver().completed_commands
    }

    pub fn completed_clicks(&self) -> &[ClickTarget] {
        &self.inner.driver().completed_clicks
    }

    pub fn completed_keys(&self) -> &[KeyPressSpec] {
        &self.inner.driver().completed_keys
    }

    pub fn clear(&mut self) {
        let d = self.inner.driver_mut();
        d.events.lock().unwrap().clear();
        d.completed_commands.clear();
        d.completed_clicks.clear();
        d.completed_keys.clear();
    }
}

impl UplinkInjector for MockInjector {
    fn injector_name(&self) -> &'static str {
        self.inner.injector_name()
    }

    fn send_command_line(
        &mut self,
        line: &str,
        check_ready: &mut dyn FnMut() -> bool,
    ) -> WbResult<()> {
        self.inner.send_command_line(line, check_ready)
    }

    fn click_client_ratio(
        &mut self,
        target: ClickTarget,
        check_ready: &mut dyn FnMut() -> bool,
    ) -> WbResult<()> {
        self.inner.click_client_ratio(target, check_ready)
    }

    fn press_key(
        &mut self,
        spec: &KeyPressSpec,
        check_ready: &mut dyn FnMut() -> bool,
    ) -> WbResult<()> {
        self.inner.press_key(spec, check_ready)
    }

    fn is_kill_switch_pressed(&self) -> bool {
        self.inner.is_kill_switch_pressed()
    }

    fn release_all(&mut self) {
        self.inner.release_all();
    }
}
