use std::sync::Arc;
use std::time::{Duration, Instant};

use tracing::{debug, warn};
use wb_types::capture::Region;
use wb_types::input::{ClickTarget, KeyModifier, KeyPressSpec, UplinkInjector};
use wb_types::{WbError, WbResult};

use crate::validate::{
    client_rects_match, split_chunks, validate_click_target, validate_command_line,
    validate_key_press, PhysicalKey, DEFAULT_CHUNK_CHARS, DEFAULT_CLICK_HOLD_MS,
};

/// Live optical probe returning `Some(true)` when WoW's chat editbox is open (`CHAT_OPEN`),
/// `Some(false)` when closed, or `None` when no optical beacon telemetry is available.
pub type ChatStateProbe = Arc<dyn Fn() -> Option<bool> + Send + Sync>;

/// Text injection strategy for `/wb9` commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputMethod {
    /// Put the command in the OS clipboard with no-history/transient markers, paste via
    /// `Ctrl+V` (Win) / `Cmd+V` (macOS), and restore the previous clipboard. Automatically
    /// falls back to [`InputMethod::Unicode`] if the clipboard is busy or holds non-text data
    /// (such as an image or copied files).
    #[default]
    Clipboard,
    /// Always inject via <= 8 char `KEYEVENTF_UNICODE` / `CGEventKeyboardSetUnicodeString` chunks.
    Unicode,
}

/// Outcome of attempting to stage a command in the OS clipboard.
pub(crate) enum ClipboardStage {
    /// Text staged in clipboard; dropping the returned guard restores the original clipboard.
    Staged(Box<dyn Send>),
    /// Clipboard is locked by another app or contains non-text rich data (image/files);
    /// caller should fall back to chunked Unicode typing without failing the command.
    FallbackToUnicode(&'static str),
}

/// Timing parameters for real OS input injection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputTiming {
    /// Fallback delay after opening chat (`Enter`) when no live `CHAT_OPEN` probe is attached.
    pub chat_open_delay: Duration,
    /// Maximum wait for live `CHAT_OPEN == true` after pressing `Enter`.
    pub chat_open_timeout: Duration,
    /// Delay after `Ctrl+V` / `Cmd+V` so WoW finishes processing `WM_PASTE` before `Enter`.
    pub paste_settle_delay: Duration,
    /// Delay between consecutive typed Unicode chunks (fallback / Unicode mode).
    pub chunk_delay: Duration,
    /// Delay after the final Unicode chunk before pressing `Enter`.
    pub pre_submit_delay: Duration,
    /// Fallback cooldown after submitting `Enter` when no live `CHAT_OPEN` probe is attached.
    pub post_submit_delay: Duration,
    /// Maximum wait for live `CHAT_OPEN == false` after submitting `Enter`.
    pub chat_close_timeout: Duration,
    /// Poll interval when waiting on live `CHAT_OPEN` transitions.
    pub chat_poll_interval: Duration,
    /// Delay after moving the mouse cursor before pressing the left button.
    pub cursor_settle_delay: Duration,
    /// Hold duration for left mouse button clicks (typically 60-80ms).
    pub click_hold: Duration,
    /// Interval used to poll the kill switch while holding the mouse button.
    pub hold_poll_interval: Duration,
    /// Maximum characters typed per chunk before re-checking `check_ready()`.
    pub chunk_chars: usize,
}

impl Default for InputTiming {
    fn default() -> Self {
        Self {
            chat_open_delay: Duration::from_millis(120),
            chat_open_timeout: Duration::from_millis(350),
            paste_settle_delay: Duration::from_millis(40),
            chunk_delay: Duration::from_millis(15),
            pre_submit_delay: Duration::from_millis(100),
            post_submit_delay: Duration::from_millis(180),
            chat_close_timeout: Duration::from_millis(400),
            chat_poll_interval: Duration::from_millis(4),
            cursor_settle_delay: Duration::from_millis(15),
            click_hold: Duration::from_millis(DEFAULT_CLICK_HOLD_MS),
            hold_poll_interval: Duration::from_millis(10),
            chunk_chars: DEFAULT_CHUNK_CHARS,
        }
    }
}

impl InputTiming {
    /// Zero-delay timing preset for deterministic offline tests.
    pub const fn instant() -> Self {
        Self {
            chat_open_delay: Duration::ZERO,
            chat_open_timeout: Duration::from_millis(50),
            paste_settle_delay: Duration::ZERO,
            chunk_delay: Duration::ZERO,
            pre_submit_delay: Duration::ZERO,
            post_submit_delay: Duration::ZERO,
            chat_close_timeout: Duration::from_millis(50),
            chat_poll_interval: Duration::ZERO,
            cursor_settle_delay: Duration::ZERO,
            click_hold: Duration::ZERO,
            hold_poll_interval: Duration::ZERO,
            chunk_chars: DEFAULT_CHUNK_CHARS,
        }
    }
}

/// Internal low-level OS (or mock) primitive driver wrapped by [`SafeInjector`].
pub(crate) trait LowLevelInput: Send {
    fn driver_name(&self) -> &'static str;

    fn preflight_check(&self) -> WbResult<()> {
        Ok(())
    }

    fn is_kill_switch_pressed(&self) -> bool;

    fn current_foreground_client_rect(&self) -> WbResult<Region>;

    fn press_enter(&mut self) -> WbResult<()>;

    fn press_escape(&mut self) -> WbResult<()>;

    fn type_unicode_chunk(&mut self, chunk: &str) -> WbResult<()>;

    /// Stage `text` into the OS clipboard with transient/no-history markers and return a Drop
    /// guard that restores the previous clipboard. Defaults to Unicode fallback.
    fn stage_clipboard(&mut self, _text: &str) -> ClipboardStage {
        ClipboardStage::FallbackToUnicode("clipboard not supported by driver")
    }

    /// Send OS paste shortcut (`Ctrl+V` on Windows, `Cmd+V` on macOS).
    fn press_paste(&mut self) -> WbResult<()> {
        Err(WbError::UnsupportedPlatform("paste not supported by driver".into()))
    }

    fn move_cursor(&mut self, x: i32, y: i32) -> WbResult<()>;

    fn mouse_left_down(&mut self) -> WbResult<()>;

    fn mouse_left_up(&mut self) -> WbResult<()>;

    fn modifier_down(&mut self, _modifier: KeyModifier) -> WbResult<()> {
        Err(WbError::UnsupportedPlatform("key injection not supported by driver".into()))
    }

    fn modifier_up(&mut self, _modifier: KeyModifier) -> WbResult<()> {
        Ok(())
    }

    fn key_down(&mut self, _key: PhysicalKey) -> WbResult<()> {
        Err(WbError::UnsupportedPlatform("key injection not supported by driver".into()))
    }

    fn key_up(&mut self, _key: PhysicalKey) -> WbResult<()> {
        Ok(())
    }

    fn release_all_inputs(&mut self);

    /// Hook called right before checking gates for chunk `chunk_index` (used by `MockInjector`).
    fn on_before_chunk(&mut self, _chunk_index: usize) {}

    /// Hook called after a command line finishes cleanly.
    fn on_command_completed(&mut self, _line: &str) {}

    /// Hook called after a click finishes cleanly.
    fn on_click_completed(&mut self, _target: ClickTarget) {}

    /// Hook called after a physical key press finishes cleanly.
    fn on_key_completed(&mut self, _spec: &KeyPressSpec) {}

    fn sleep(&self, dur: Duration) {
        if !dur.is_zero() {
            std::thread::sleep(dur);
        }
    }
}

/// RAII guard that guarantees the left mouse button is released on every exit path,
/// including errors, kill-switch aborts, and panics.
struct LeftButtonGuard<'a, D: LowLevelInput> {
    driver: &'a mut D,
    pressed: bool,
}

impl<'a, D: LowLevelInput> LeftButtonGuard<'a, D> {
    fn press(driver: &'a mut D) -> WbResult<Self> {
        driver.mouse_left_down()?;
        Ok(Self {
            driver,
            pressed: true,
        })
    }

    fn driver(&self) -> &D {
        self.driver
    }

    fn release(mut self) -> WbResult<()> {
        if self.pressed {
            self.pressed = false;
            self.driver.mouse_left_up()?;
        }
        Ok(())
    }
}

impl<D: LowLevelInput> Drop for LeftButtonGuard<'_, D> {
    fn drop(&mut self) {
        if self.pressed {
            self.pressed = false;
            let _ = self.driver.mouse_left_up();
        }
    }
}

/// RAII guard that guarantees any pressed key AND modifier keys are released in reverse order
/// on every exit path (normal completion, abort, kill switch, or panic unwind).
struct KeyComboGuard<'a, D: LowLevelInput> {
    driver: &'a mut D,
    pressed_modifiers: Vec<KeyModifier>,
    pressed_key: Option<PhysicalKey>,
}

impl<'a, D: LowLevelInput> KeyComboGuard<'a, D> {
    fn new(driver: &'a mut D) -> Self {
        Self {
            driver,
            pressed_modifiers: Vec::with_capacity(3),
            pressed_key: None,
        }
    }

    fn driver(&self) -> &D {
        self.driver
    }

    fn press_modifier(&mut self, m: KeyModifier) -> WbResult<()> {
        self.driver.modifier_down(m)?;
        self.pressed_modifiers.push(m);
        Ok(())
    }

    fn press_key(&mut self, k: PhysicalKey) -> WbResult<()> {
        self.driver.key_down(k)?;
        self.pressed_key = Some(k);
        Ok(())
    }

    fn release_key(&mut self) -> WbResult<()> {
        if let Some(k) = self.pressed_key.take() {
            self.driver.key_up(k)?;
        }
        Ok(())
    }

    fn release_all(mut self) -> WbResult<()> {
        self.release_key()?;
        while let Some(m) = self.pressed_modifiers.pop() {
            self.driver.modifier_up(m)?;
        }
        Ok(())
    }
}

impl<D: LowLevelInput> Drop for KeyComboGuard<'_, D> {
    fn drop(&mut self) {
        if let Some(k) = self.pressed_key.take() {
            let _ = self.driver.key_up(k);
        }
        while let Some(m) = self.pressed_modifiers.pop() {
            let _ = self.driver.modifier_up(m);
        }
    }
}

/// Shared safety state machine enforcing allowlisting, closed-loop `CHAT_OPEN` handshake,
/// clipboard-paste-with-Unicode-fallback, chunked foreground/kill-switch gating, safe Esc
/// semantics, window-size verification, and RAII button release across all backends.
pub(crate) struct SafeInjector<D: LowLevelInput> {
    driver: D,
    timing: InputTiming,
    method: InputMethod,
    chat_probe: Option<ChatStateProbe>,
}

impl<D: LowLevelInput> SafeInjector<D> {
    pub(crate) fn new(driver: D, timing: InputTiming) -> Self {
        Self {
            driver,
            timing,
            method: InputMethod::Unicode,
            chat_probe: None,
        }
    }

    pub(crate) fn with_method(mut self, method: InputMethod) -> Self {
        self.method = method;
        self
    }

    pub(crate) fn with_chat_probe(mut self, probe: Option<ChatStateProbe>) -> Self {
        self.chat_probe = probe;
        self
    }

    pub(crate) fn set_method(&mut self, method: InputMethod) {
        self.method = method;
    }

    pub(crate) fn set_chat_probe(&mut self, probe: Option<ChatStateProbe>) {
        self.chat_probe = probe;
    }

    pub(crate) fn driver(&self) -> &D {
        &self.driver
    }

    pub(crate) fn driver_mut(&mut self) -> &mut D {
        &mut self.driver
    }

    fn check_gate(
        &mut self,
        check_ready: &mut dyn FnMut() -> bool,
        stage: &str,
        chat_opened: bool,
    ) -> WbResult<()> {
        if self.driver.is_kill_switch_pressed() {
            warn!(stage, "kill switch pressed during uplink injection");
            // CRITICAL: Only dismiss the WoW chat box with Esc when `check_ready()` confirms
            // WoW is still the foreground window. NEVER send Esc to another window.
            if chat_opened && check_ready() {
                let _ = self.driver.press_escape();
            }
            return Err(WbError::UplinkAborted(format!(
                "kill switch pressed {stage}"
            )));
        }

        if !check_ready() {
            warn!(stage, "check_ready returned false; aborting uplink without Esc");
            return Err(WbError::UplinkAborted(format!("target not ready {stage}")));
        }

        Ok(())
    }

    /// Wait until optical `CHAT_OPEN` matches `expected_open`, or fall back to `fallback_delay`
    /// when no live probe is attached.
    fn wait_for_chat_state(
        &mut self,
        expected_open: bool,
        timeout: Duration,
        fallback_delay: Duration,
        check_ready: &mut dyn FnMut() -> bool,
        abort_on_timeout: bool,
    ) -> WbResult<()> {
        let Some(probe) = self.chat_probe.clone() else {
            self.driver.sleep(fallback_delay);
            return Ok(());
        };

        let Some(_) = probe() else {
            self.driver.sleep(fallback_delay);
            return Ok(());
        };

        let deadline = Instant::now() + timeout;
        loop {
            if self.driver.is_kill_switch_pressed() {
                return Err(WbError::UplinkAborted(
                    "kill switch pressed while waiting for WoW chat state".into(),
                ));
            }
            if !check_ready() {
                return Err(WbError::UplinkAborted(
                    "target not ready while waiting for WoW chat state".into(),
                ));
            }
            if probe() == Some(expected_open) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                if abort_on_timeout {
                    return Err(WbError::UplinkAborted(format!(
                        "WoW chat box did not transition to open={expected_open} within {}ms",
                        timeout.as_millis()
                    )));
                }
                debug!(
                    expected_open,
                    "chat state wait timed out after submit; continuing"
                );
                return Ok(());
            }
            self.driver.sleep(self.timing.chat_poll_interval);
        }
    }

    fn type_chunked_unicode(
        &mut self,
        line: &str,
        check_ready: &mut dyn FnMut() -> bool,
    ) -> WbResult<()> {
        let chunks = split_chunks(line, self.timing.chunk_chars);
        for (idx, chunk) in chunks.iter().enumerate() {
            self.driver.on_before_chunk(idx);
            self.check_gate(check_ready, &format!("before chunk {idx}"), true)?;
            self.driver.type_unicode_chunk(chunk)?;
            self.driver.sleep(self.timing.chunk_delay);
        }
        self.driver.sleep(self.timing.pre_submit_delay);
        Ok(())
    }
}

impl<D: LowLevelInput> UplinkInjector for SafeInjector<D> {
    fn injector_name(&self) -> &'static str {
        self.driver.driver_name()
    }

    fn send_command_line(
        &mut self,
        line: &str,
        check_ready: &mut dyn FnMut() -> bool,
    ) -> WbResult<()> {
        validate_command_line(line)?;
        self.driver.preflight_check()?;

        // 1. Verify foreground + kill switch before opening chat.
        self.check_gate(check_ready, "before opening chat", false)?;

        debug!(
            injector = self.driver.driver_name(),
            method = ?self.method,
            bytes = line.len(),
            "opening WoW chat for /wb9 uplink"
        );
        self.driver.press_enter()?;

        // 2. Closed-loop wait for WoW `CHAT_OPEN == true` (prevents Ctrl+V/Cmd+V from ever
        //    hitting an in-game keybind if the chat box did not open!).
        self.wait_for_chat_state(
            true,
            self.timing.chat_open_timeout,
            self.timing.chat_open_delay,
            check_ready,
            true,
        )?;

        // 3. Inject command line via clipboard paste (with auto-fallback) or chunked Unicode.
        let mut _clipboard_guard: Option<Box<dyn Send>> = None;
        let used_clipboard = if self.method == InputMethod::Clipboard {
            match self.driver.stage_clipboard(line) {
                ClipboardStage::Staged(guard) => {
                    _clipboard_guard = Some(guard);
                    self.check_gate(check_ready, "before pasting clipboard", true)?;
                    self.driver.press_paste()?;
                    self.driver.sleep(self.timing.paste_settle_delay);
                    true
                }
                ClipboardStage::FallbackToUnicode(reason) => {
                    debug!(reason, "falling back to chunked Unicode typing");
                    false
                }
            }
        } else {
            false
        };

        if !used_clipboard {
            self.type_chunked_unicode(line, check_ready)?;
        }

        // 4. Re-verify readiness before pressing Enter to submit.
        self.check_gate(check_ready, "before submitting command", true)?;
        self.driver.press_enter()?;

        // 5. Closed-loop wait for WoW `CHAT_OPEN == false` before restoring clipboard / returning.
        let _ = self.wait_for_chat_state(
            false,
            self.timing.chat_close_timeout,
            self.timing.post_submit_delay,
            check_ready,
            false,
        );
        drop(_clipboard_guard);

        self.driver.on_command_completed(line);
        Ok(())
    }

    fn click_client_ratio(
        &mut self,
        target: ClickTarget,
        check_ready: &mut dyn FnMut() -> bool,
    ) -> WbResult<()> {
        let (abs_x, abs_y) = validate_click_target(target)?;
        self.driver.preflight_check()?;

        // 1. Pre-move readiness + kill switch + client rect check.
        self.check_gate(check_ready, "before moving cursor for click", false)?;
        let actual_rect = self.driver.current_foreground_client_rect()?;
        if !client_rects_match(actual_rect, target.expected_client_rect) {
            return Err(WbError::UplinkAborted(format!(
                "client rect mismatch before click: expected {:?}, got {:?}",
                target.expected_client_rect, actual_rect
            )));
        }

        // 2. Move cursor and let UI hover state settle.
        self.driver.move_cursor(abs_x, abs_y)?;
        self.driver.sleep(self.timing.cursor_settle_delay);

        // 3. Re-verify readiness, kill switch, and window geometry immediately before clicking.
        self.check_gate(check_ready, "before pressing mouse button", false)?;
        let actual_rect = self.driver.current_foreground_client_rect()?;
        if !client_rects_match(actual_rect, target.expected_client_rect) {
            return Err(WbError::UplinkAborted(format!(
                "client rect changed before click press: expected {:?}, got {:?}",
                target.expected_client_rect, actual_rect
            )));
        }

        // 4. Press left mouse button under RAII guard so release is guaranteed on any exit path.
        let guard = LeftButtonGuard::press(&mut self.driver)?;
        let mut aborted_during_hold = false;

        if !self.timing.click_hold.is_zero() {
            let poll_step = if self.timing.hold_poll_interval.is_zero() {
                self.timing.click_hold
            } else {
                self.timing.hold_poll_interval
            };
            let mut remaining = self.timing.click_hold;
            while !remaining.is_zero() {
                if guard.driver().is_kill_switch_pressed() {
                    aborted_during_hold = true;
                    break;
                }
                let step = remaining.min(poll_step);
                guard.driver().sleep(step);
                remaining = remaining.saturating_sub(step);
            }
        } else if guard.driver().is_kill_switch_pressed() {
            aborted_during_hold = true;
        }

        guard.release()?;

        if aborted_during_hold {
            return Err(WbError::UplinkAborted(
                "kill switch pressed during click hold".into(),
            ));
        }

        self.driver.on_click_completed(target);
        Ok(())
    }

    fn press_key(
        &mut self,
        spec: &KeyPressSpec,
        check_ready: &mut dyn FnMut() -> bool,
    ) -> WbResult<()> {
        let validated = validate_key_press(spec)?;
        self.driver.preflight_check()?;

        // 1. Verify readiness + kill switch before pressing any modifier or key.
        self.check_gate(check_ready, "before key press", false)?;

        let hold_dur = if self.timing.click_hold.is_zero() {
            // Preserve zero-delay instant mode in offline tests (`InputTiming::instant()`).
            Duration::ZERO
        } else {
            Duration::from_millis(u64::from(validated.hold_ms))
        };
        let mod_settle = if self.timing.click_hold.is_zero() {
            Duration::ZERO
        } else {
            Duration::from_millis(8)
        };
        let poll_step = if self.timing.hold_poll_interval.is_zero() {
            hold_dur
        } else {
            self.timing.hold_poll_interval
        };

        let mut aborted_reason: Option<&'static str> = None;
        {
            let mut guard = KeyComboGuard::new(&mut self.driver);

            // 2. Press modifiers (Shift/Ctrl/Alt) under RAII guard.
            for &m in &validated.modifiers {
                guard.press_modifier(m)?;
            }
            if !validated.modifiers.is_empty() && !mod_settle.is_zero() {
                guard.driver().sleep(mod_settle);
            }

            // 3. Re-verify readiness & kill switch right before main key down.
            if guard.driver().is_kill_switch_pressed() {
                return Err(WbError::UplinkAborted(
                    "kill switch pressed before key down".into(),
                ));
            }
            if !check_ready() {
                return Err(WbError::UplinkAborted(
                    "target not ready before key down".into(),
                ));
            }

            // 4. Press main key and hold with live kill-switch & readiness polling.
            guard.press_key(validated.key)?;
            let mut remaining = hold_dur;
            while !remaining.is_zero() {
                if guard.driver().is_kill_switch_pressed() {
                    aborted_reason = Some("kill switch pressed during key hold");
                    break;
                }
                if !check_ready() {
                    aborted_reason = Some("target not ready during key hold");
                    break;
                }
                let step = remaining.min(poll_step);
                guard.driver().sleep(step);
                remaining = remaining.saturating_sub(step);
            }

            // 5. Release main key first, then settle briefly, then release modifiers cleanly.
            guard.release_key()?;
            if !validated.modifiers.is_empty() && !mod_settle.is_zero() {
                guard.driver().sleep(mod_settle);
            }
            guard.release_all()?;
        }

        if let Some(reason) = aborted_reason {
            return Err(WbError::UplinkAborted(reason.into()));
        }

        self.driver.on_key_completed(spec);
        Ok(())
    }

    fn is_kill_switch_pressed(&self) -> bool {
        self.driver.is_kill_switch_pressed()
    }

    fn release_all(&mut self) {
        self.driver.release_all_inputs();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    struct PanicDuringHoldDriver {
        down_count: usize,
        up_count: usize,
        panic_on_sleep: bool,
        kill_after_down: bool,
        killed: bool,
    }

    impl LowLevelInput for PanicDuringHoldDriver {
        fn driver_name(&self) -> &'static str {
            "panic-test"
        }

        fn is_kill_switch_pressed(&self) -> bool {
            self.killed
        }

        fn current_foreground_client_rect(&self) -> WbResult<Region> {
            Ok(Region {
                x: 0,
                y: 0,
                width: 1000,
                height: 800,
            })
        }

        fn press_enter(&mut self) -> WbResult<()> {
            Ok(())
        }

        fn press_escape(&mut self) -> WbResult<()> {
            Ok(())
        }

        fn type_unicode_chunk(&mut self, _chunk: &str) -> WbResult<()> {
            Ok(())
        }

        fn move_cursor(&mut self, _x: i32, _y: i32) -> WbResult<()> {
            Ok(())
        }

        fn mouse_left_down(&mut self) -> WbResult<()> {
            self.down_count += 1;
            if self.kill_after_down {
                self.killed = true;
            }
            Ok(())
        }

        fn mouse_left_up(&mut self) -> WbResult<()> {
            self.up_count += 1;
            Ok(())
        }

        fn release_all_inputs(&mut self) {}

        fn sleep(&self, dur: Duration) {
            if self.panic_on_sleep && !dur.is_zero() {
                panic!("simulated panic during click hold");
            }
        }
    }

    #[test]
    fn raii_guard_releases_left_button_on_panic_unwind() {
        let mut timing = InputTiming::instant();
        timing.click_hold = Duration::from_millis(20);
        let mut injector = SafeInjector::new(
            PanicDuringHoldDriver {
                down_count: 0,
                up_count: 0,
                panic_on_sleep: true,
                kill_after_down: false,
                killed: false,
            },
            timing,
        );

        let target = ClickTarget {
            x_ratio: 0.5,
            y_ratio: 0.5,
            expected_client_rect: Region {
                x: 0,
                y: 0,
                width: 1000,
                height: 800,
            },
        };

        let result = catch_unwind(AssertUnwindSafe(|| {
            let _ = injector.click_client_ratio(target, &mut || true);
        }));
        assert!(result.is_err(), "expected simulated panic");
        assert_eq!(injector.driver().down_count, 1);
        assert_eq!(
            injector.driver().up_count,
            1,
            "RAII LeftButtonGuard MUST release mouse button on unwind"
        );
    }

    #[test]
    fn kill_switch_during_click_hold_releases_button_and_aborts() {
        let mut timing = InputTiming::instant();
        timing.click_hold = Duration::from_millis(20);
        let mut injector = SafeInjector::new(
            PanicDuringHoldDriver {
                down_count: 0,
                up_count: 0,
                panic_on_sleep: false,
                kill_after_down: true,
                killed: false,
            },
            timing,
        );

        let target = ClickTarget {
            x_ratio: 0.5,
            y_ratio: 0.5,
            expected_client_rect: Region {
                x: 0,
                y: 0,
                width: 1000,
                height: 800,
            },
        };

        let err = injector
            .click_client_ratio(target, &mut || true)
            .expect_err("kill switch during hold must return UplinkAborted");
        assert!(matches!(err, WbError::UplinkAborted(_)));
        assert_eq!(injector.driver().down_count, 1);
        assert_eq!(injector.driver().up_count, 1);
    }
}
