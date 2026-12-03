use std::mem::size_of;
use std::ptr;
use std::sync::OnceLock;
use std::time::Duration;

use wb_types::capture::Region;
use wb_types::input::{ClickTarget, KeyModifier, KeyPressSpec, UplinkInjector};
use wb_types::{WbError, WbResult};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_LOCALE, CF_OEMTEXT, CF_TEXT, CF_UNICODETEXT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT, VIRTUAL_KEY, VK_F10,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetForegroundWindow, SetCursorPos};

use crate::driver::{
    ChatStateProbe, ClipboardStage, InputMethod, InputTiming, LowLevelInput, SafeInjector,
};
use crate::validate::PhysicalKey;

const SCAN_ENTER: u16 = 0x1C;
const SCAN_ESCAPE: u16 = 0x01;
const SCAN_LCTRL: u16 = 0x1D;
const SCAN_LSHIFT: u16 = 0x2A;
const SCAN_RSHIFT: u16 = 0x36;
const SCAN_LALT: u16 = 0x38;
const SCAN_V: u16 = 0x2F;

/// Official Microsoft clipboard formats telling Windows 10/11 Clipboard History (`Win+V`),
/// Cloud Clipboard, and clipboard monitors to ignore our transient `/wb9` paste.
struct WinNoHistoryFormats {
    exclude_monitor: u32,
    can_history: u32,
    can_cloud: u32,
}

fn no_history_formats() -> &'static WinNoHistoryFormats {
    static FORMATS: OnceLock<WinNoHistoryFormats> = OnceLock::new();
    FORMATS.get_or_init(|| {
        let reg = |name: &str| -> u32 {
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: Null-terminated UTF-16 string passed to `RegisterClipboardFormatW`.
            unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) }
        };
        WinNoHistoryFormats {
            exclude_monitor: reg("ExcludeClipboardContentFromMonitorProcessing"),
            can_history: reg("CanIncludeInClipboardHistory"),
            can_cloud: reg("CanUploadToCloudClipboard"),
        }
    })
}

fn open_clipboard_with_retry() -> bool {
    for _ in 0..3 {
        // SAFETY: Opening clipboard for current thread without owner HWND.
        if unsafe { OpenClipboard(None) }.is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

/// Allocate a `GMEM_MOVEABLE` HGLOBAL containing `bytes`.
unsafe fn alloc_hglobal(bytes: &[u8]) -> Option<HGLOBAL> {
    let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).ok()?;
    let ptr = GlobalLock(hmem);
    if ptr.is_null() {
        let _ = GlobalFree(hmem);
        return None;
    }
    ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
    let _ = GlobalUnlock(hmem);
    Some(hmem)
}

/// Read current `CF_UNICODETEXT` (UTF-16 including trailing NUL) while clipboard is already open.
unsafe fn read_current_unicode_text() -> Option<Vec<u16>> {
    let handle = GetClipboardData(u32::from(CF_UNICODETEXT.0)).ok()?;
    if handle.0.is_null() {
        return None;
    }
    let hmem = HGLOBAL(handle.0);
    let ptr = GlobalLock(hmem) as *const u16;
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    // Cap scan at 2 MiB of UTF-16 code units as a safety bound.
    while len < 1_048_576 && *ptr.add(len) != 0 {
        len += 1;
    }
    let mut out = Vec::with_capacity(len + 1);
    out.extend_from_slice(std::slice::from_raw_parts(ptr, len));
    out.push(0);
    let _ = GlobalUnlock(hmem);
    Some(out)
}

unsafe fn set_unicode_text_with_flags(utf16_nul: &[u16], add_no_history: bool) -> bool {
    if EmptyClipboard().is_err() {
        return false;
    }
    let byte_slice =
        std::slice::from_raw_parts(utf16_nul.as_ptr().cast::<u8>(), utf16_nul.len() * 2);
    let Some(hmem) = alloc_hglobal(byte_slice) else {
        return false;
    };
    if SetClipboardData(u32::from(CF_UNICODETEXT.0), HANDLE(hmem.0)).is_err() {
        let _ = GlobalFree(hmem);
        return false;
    }
    if add_no_history {
        let fmts = no_history_formats();
        let zero_dword = 0u32.to_ne_bytes();
        for fmt in [fmts.exclude_monitor, fmts.can_history, fmts.can_cloud] {
            if fmt != 0 {
                if let Some(fh) = alloc_hglobal(&zero_dword) {
                    if SetClipboardData(fmt, HANDLE(fh.0)).is_err() {
                        let _ = GlobalFree(fh);
                    }
                }
            }
        }
    }
    true
}

/// RAII Windows clipboard guard: writes transient `/wb9` text with no-history flags and restores
/// the user's previous plain text (or empties clipboard if originally empty) on Drop.
struct WinClipboardGuard {
    staged_utf16: Vec<u16>,
    backup: Option<Vec<u16>>,
}

impl WinClipboardGuard {
    fn stage(text: &str) -> ClipboardStage {
        let fmts = no_history_formats();
        if !open_clipboard_with_retry() {
            return ClipboardStage::FallbackToUnicode("Windows clipboard busy");
        }

        // SAFETY: Clipboard is open on the current thread and closed before returning.
        unsafe {
            // Inspect existing clipboard formats: NEVER overwrite non-text rich data (images, files, OLE).
            let mut has_text = false;
            let mut has_rich = false;
            let mut cur = EnumClipboardFormats(0);
            while cur != 0 {
                let is_plain_text = cur == u32::from(CF_UNICODETEXT.0)
                    || cur == u32::from(CF_TEXT.0)
                    || cur == u32::from(CF_OEMTEXT.0)
                    || cur == u32::from(CF_LOCALE.0)
                    || cur == fmts.exclude_monitor
                    || cur == fmts.can_history
                    || cur == fmts.can_cloud;
                if cur == u32::from(CF_UNICODETEXT.0) {
                    has_text = true;
                }
                if !is_plain_text {
                    has_rich = true;
                    break;
                }
                cur = EnumClipboardFormats(cur);
            }

            if has_rich {
                let _ = CloseClipboard();
                return ClipboardStage::FallbackToUnicode(
                    "clipboard holds non-text data (image/files); preserving it",
                );
            }

            let backup = if has_text {
                read_current_unicode_text()
            } else {
                None
            };

            let staged_utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let ok = set_unicode_text_with_flags(&staged_utf16, true);
            let _ = CloseClipboard();

            if !ok {
                return ClipboardStage::FallbackToUnicode("SetClipboardData failed");
            }

            ClipboardStage::Staged(Box::new(Self {
                staged_utf16,
                backup,
            }))
        }
    }
}

impl Drop for WinClipboardGuard {
    fn drop(&mut self) {
        if !open_clipboard_with_retry() {
            return;
        }
        // SAFETY: Clipboard is open on the current thread; only restore if our staged text is still active.
        unsafe {
            let still_ours = read_current_unicode_text().as_deref() == Some(&self.staged_utf16);
            if still_ours {
                if let Some(ref prev) = self.backup {
                    let _ = set_unicode_text_with_flags(prev, true);
                } else {
                    let _ = EmptyClipboard();
                }
            }
            let _ = CloseClipboard();
        }
    }
}

struct WindowsDriver {
    kill_switch_vk: i32,
}

impl WindowsDriver {
    fn new(kill_switch_vk: i32) -> Self {
        Self { kill_switch_vk }
    }

    fn dispatch_inputs(inputs: &[INPUT], context: &str) -> WbResult<()> {
        if inputs.is_empty() {
            return Ok(());
        }
        // SAFETY: `inputs` is a valid contiguous slice of `INPUT` structs with exact `size_of::<INPUT>()`.
        let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            return Err(WbError::UplinkAborted(format!(
                "SendInput sent {sent}/{} events ({context}); target may be elevated (UIPI) or desktop locked",
                inputs.len()
            )));
        }
        Ok(())
    }

    fn key_scan_input(scan_code: u16, key_up: bool) -> INPUT {
        let mut flags = KEYEVENTF_SCANCODE;
        if key_up {
            flags |= KEYEVENTF_KEYUP;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: scan_code,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    /// Extended scan-code keyboard event (e.g., `KEYEVENTF_EXTENDEDKEY | 0x1D` = Right Ctrl / `VK_RCONTROL`).
    /// Using Right Ctrl avoids common Mac-style `LCtrl <-> LAlt` remappers (PowerToys / SharpKeys).
    fn key_scan_ext_input(scan_code: u16, key_up: bool) -> INPUT {
        let mut flags = KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY;
        if key_up {
            flags |= KEYEVENTF_KEYUP;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: scan_code,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn key_unicode_input(code_unit: u16, key_up: bool) -> INPUT {
        let mut flags = KEYEVENTF_UNICODE;
        if key_up {
            flags |= KEYEVENTF_KEYUP;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: code_unit,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn mouse_button_input(
        flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS,
    ) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn send_scan_tap(scan_code: u16, label: &str) -> WbResult<()> {
        Self::dispatch_inputs(&[Self::key_scan_input(scan_code, false)], label)?;
        std::thread::sleep(Duration::from_millis(15));
        Self::dispatch_inputs(&[Self::key_scan_input(scan_code, true)], label)
    }
}

/// RAII guard ensuring Right Ctrl is always released after `RCtrl+V`.
struct CtrlKeyGuard;

impl Drop for CtrlKeyGuard {
    fn drop(&mut self) {
        let _ = WindowsDriver::dispatch_inputs(
            &[WindowsDriver::key_scan_ext_input(SCAN_LCTRL, true)],
            "release RCtrl",
        );
    }
}

impl LowLevelInput for WindowsDriver {
    fn driver_name(&self) -> &'static str {
        "windows-sendinput"
    }

    fn is_kill_switch_pressed(&self) -> bool {
        // SAFETY: `GetAsyncKeyState` is a thread-safe Win32 key state query.
        let state = unsafe { GetAsyncKeyState(self.kill_switch_vk) };
        (state as u16 & 0x8000) != 0
    }

    fn current_foreground_client_rect(&self) -> WbResult<Region> {
        // SAFETY: Win32 window/client coordinate queries on the current foreground HWND.
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0.is_null() {
                return Err(WbError::UplinkAborted(
                    "no foreground window available".into(),
                ));
            }
            let mut rect = RECT::default();
            GetClientRect(hwnd, &mut rect)
                .map_err(|e| WbError::UplinkAborted(format!("GetClientRect failed: {e}")))?;
            let mut origin = POINT {
                x: rect.left,
                y: rect.top,
            };
            if !ClientToScreen(hwnd, &mut origin).as_bool() {
                return Err(WbError::UplinkAborted("ClientToScreen failed".into()));
            }
            let width = rect.right.saturating_sub(rect.left).max(0) as u32;
            let height = rect.bottom.saturating_sub(rect.top).max(0) as u32;
            Ok(Region {
                x: origin.x,
                y: origin.y,
                width,
                height,
            })
        }
    }

    fn press_enter(&mut self) -> WbResult<()> {
        Self::send_scan_tap(SCAN_ENTER, "Enter")
    }

    fn press_escape(&mut self) -> WbResult<()> {
        Self::send_scan_tap(SCAN_ESCAPE, "Escape")
    }

    fn type_unicode_chunk(&mut self, chunk: &str) -> WbResult<()> {
        let mut events = Vec::with_capacity(chunk.len() * 2);
        for unit in chunk.encode_utf16() {
            events.push(Self::key_unicode_input(unit, false));
            events.push(Self::key_unicode_input(unit, true));
        }
        Self::dispatch_inputs(&events, "unicode chunk")
    }

    fn stage_clipboard(&mut self, text: &str) -> ClipboardStage {
        WinClipboardGuard::stage(text)
    }

    fn press_paste(&mut self) -> WbResult<()> {
        // Use Right Ctrl (VK_RCONTROL via EXTENDEDKEY) to avoid common LCtrl<->LAlt remaps.
        Self::dispatch_inputs(&[Self::key_scan_ext_input(SCAN_LCTRL, false)], "RCtrl down")?;
        let _ctrl_guard = CtrlKeyGuard;
        std::thread::sleep(Duration::from_millis(15));
        Self::dispatch_inputs(&[Self::key_scan_input(SCAN_V, false)], "V down")?;
        std::thread::sleep(Duration::from_millis(15));
        Self::dispatch_inputs(&[Self::key_scan_input(SCAN_V, true)], "V up")?;
        std::thread::sleep(Duration::from_millis(10));
        Ok(())
    }

    fn move_cursor(&mut self, x: i32, y: i32) -> WbResult<()> {
        // SAFETY: Moves the system cursor to validated screen coordinates inside the WoW client rect.
        unsafe {
            SetCursorPos(x, y)
                .map_err(|e| WbError::UplinkAborted(format!("SetCursorPos({x}, {y}) failed: {e}")))
        }
    }

    fn mouse_left_down(&mut self) -> WbResult<()> {
        let events = [Self::mouse_button_input(MOUSEEVENTF_LEFTDOWN)];
        Self::dispatch_inputs(&events, "left button down")
    }

    fn mouse_left_up(&mut self) -> WbResult<()> {
        let events = [Self::mouse_button_input(MOUSEEVENTF_LEFTUP)];
        Self::dispatch_inputs(&events, "left button up")
    }

    fn modifier_down(&mut self, modifier: KeyModifier) -> WbResult<()> {
        // Use Right Ctrl & Right Alt (EXTENDEDKEY) so common Mac-style `LCtrl <-> LAlt`
        // remappers (PowerToys / SharpKeys) never invert Ctrl and Alt modifiers!
        let ev = match modifier {
            KeyModifier::Shift => Self::key_scan_input(SCAN_LSHIFT, false),
            KeyModifier::Ctrl => Self::key_scan_ext_input(SCAN_LCTRL, false),
            KeyModifier::Alt => Self::key_scan_ext_input(SCAN_LALT, false),
        };
        Self::dispatch_inputs(&[ev], "modifier down")
    }

    fn modifier_up(&mut self, modifier: KeyModifier) -> WbResult<()> {
        let ev = match modifier {
            KeyModifier::Shift => Self::key_scan_input(SCAN_LSHIFT, true),
            KeyModifier::Ctrl => Self::key_scan_ext_input(SCAN_LCTRL, true),
            KeyModifier::Alt => Self::key_scan_ext_input(SCAN_LALT, true),
        };
        Self::dispatch_inputs(&[ev], "modifier up")
    }

    fn key_down(&mut self, key: PhysicalKey) -> WbResult<()> {
        let ev = if key.win_extended {
            Self::key_scan_ext_input(key.win_scan, false)
        } else {
            Self::key_scan_input(key.win_scan, false)
        };
        Self::dispatch_inputs(&[ev], key.canonical)
    }

    fn key_up(&mut self, key: PhysicalKey) -> WbResult<()> {
        let ev = if key.win_extended {
            Self::key_scan_ext_input(key.win_scan, true)
        } else {
            Self::key_scan_input(key.win_scan, true)
        };
        Self::dispatch_inputs(&[ev], key.canonical)
    }

    fn release_all_inputs(&mut self) {
        let events = [
            Self::mouse_button_input(MOUSEEVENTF_LEFTUP),
            Self::key_scan_input(SCAN_LSHIFT, true),
            Self::key_scan_input(SCAN_RSHIFT, true),
            Self::key_scan_input(SCAN_LCTRL, true),
            Self::key_scan_ext_input(SCAN_LCTRL, true),
            Self::key_scan_input(SCAN_LALT, true),
            Self::key_scan_ext_input(SCAN_LALT, true),
            Self::key_scan_input(SCAN_V, true),
            Self::key_scan_input(SCAN_ENTER, true),
            Self::key_scan_input(SCAN_ESCAPE, true),
        ];
        let _ = Self::dispatch_inputs(&events, "release_all");
    }
}

/// Windows `SendInput` uplink injector supporting no-history Clipboard Paste (`Ctrl+V`)
/// with automatic Unicode fallback, live `CHAT_OPEN` closed-loop handshake, `F10` kill switch,
/// and RAII button/modifier release.
pub struct WindowsInjector {
    inner: SafeInjector<WindowsDriver>,
}

impl Default for WindowsInjector {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsInjector {
    pub fn new() -> Self {
        let timing = InputTiming {
            chunk_chars: crate::validate::MAX_COMMAND_BYTES,
            chunk_delay: Duration::ZERO,
            pre_submit_delay: Duration::from_millis(35),
            ..InputTiming::default()
        };
        Self::with_options(timing, i32::from(VK_F10.0), InputMethod::Unicode, None)
    }

    pub fn with_options(
        timing: InputTiming,
        kill_switch_vk: i32,
        method: InputMethod,
        chat_probe: Option<ChatStateProbe>,
    ) -> Self {
        Self {
            inner: SafeInjector::new(WindowsDriver::new(kill_switch_vk), timing)
                .with_method(method)
                .with_chat_probe(chat_probe),
        }
    }
}

impl UplinkInjector for WindowsInjector {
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
