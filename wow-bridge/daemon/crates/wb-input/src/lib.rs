//! Task B: Cross-platform safe uplink `/wb9` and hardware-click injector.
//! Supports no-history/transient Clipboard Paste (`Ctrl+V` on Windows, `Cmd+V` on macOS)
//! with automatic Unicode fallback and closed-loop `CHAT_OPEN` optical handshake.

mod driver;
mod mock;
mod validate;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

pub use driver::{ChatStateProbe, InputMethod, InputTiming};
pub use mock::{MockEvent, MockInjector};
pub use validate::{
    client_rects_match, resolve_physical_key, split_chunks, validate_click_target,
    validate_command_line, validate_key_press, PhysicalKey, ValidatedKeyPress, DEFAULT_CHUNK_CHARS,
    DEFAULT_CLICK_HOLD_MS, MAX_COMMAND_BYTES, REQUIRED_PREFIX,
};

#[cfg(target_os = "macos")]
pub use macos::MacOsInjector;
#[cfg(target_os = "windows")]
pub use windows::WindowsInjector;

use wb_types::input::UplinkInjector;
use wb_types::WbResult;

/// Construct the native platform uplink injector with the recommended default method
/// (kernel-atomic single-`SendInput` Unicode on Windows; transient Clipboard Paste on macOS).
pub fn create_default_injector() -> WbResult<Box<dyn UplinkInjector>> {
    #[cfg(target_os = "windows")]
    let default_method = InputMethod::Unicode;
    #[cfg(not(target_os = "windows"))]
    let default_method = InputMethod::Clipboard;
    create_injector(default_method, None)
}

/// Construct the native platform uplink injector with an explicit [`InputMethod`]
/// and optional live optical `CHAT_OPEN` [`ChatStateProbe`].
pub fn create_injector(
    method: InputMethod,
    chat_probe: Option<ChatStateProbe>,
) -> WbResult<Box<dyn UplinkInjector>> {
    #[cfg(target_os = "windows")]
    {
        // On Windows, `SendInput(&events)` inserts the entire array serially and atomically
        // without interleaving user keypresses, so sending the full <=250B command in one
        // `KEYEVENTF_UNICODE` call is atomic, modifier-free, clipboard-free, and IME-proof.
        let timing = InputTiming {
            chunk_chars: MAX_COMMAND_BYTES,
            chunk_delay: std::time::Duration::ZERO,
            pre_submit_delay: std::time::Duration::from_millis(35),
            ..InputTiming::default()
        };
        Ok(Box::new(WindowsInjector::with_options(
            timing,
            0x79, // VK_F10
            method,
            chat_probe,
        )))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(MacOsInjector::with_options(
            InputTiming::default(),
            0x6D, // kVK_F10
            method,
            chat_probe,
        )))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (method, chat_probe);
        Err(wb_types::WbError::UnsupportedPlatform(
            "native uplink injection is available on Windows and macOS".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use wb_types::capture::Region;
    use wb_types::input::ClickTarget;
    use wb_types::WbError;

    fn sample_rect() -> Region {
        Region {
            x: 100,
            y: 200,
            width: 1600,
            height: 900,
        }
    }

    #[test]
    fn command_validation_rejects_unsafe_lines_and_accepts_valid_wb9() {
        assert!(validate_command_line("/wb9 q 1 ah.scan {} #abcd").is_ok());
        let max_line = format!("/wb9 {}", "a".repeat(MAX_COMMAND_BYTES - 5));
        assert_eq!(max_line.len(), MAX_COMMAND_BYTES);
        assert!(validate_command_line(&max_line).is_ok());

        for bad in [
            "/say hello",
            "/reload",
            "/wb9",
            "/wb9x q 1",
            " /wb9 q 1",
            "wb9 q 1",
            "/wb9    ",
        ] {
            assert!(
                matches!(validate_command_line(bad), Err(WbError::InvalidUplinkLine(_))),
                "expected InvalidUplinkLine for {bad:?}"
            );
        }

        assert!(matches!(
            validate_command_line("/wb9 q 1 |cff00ff00hi|r #1234"),
            Err(WbError::InvalidUplinkLine(_))
        ));

        for bad in [
            "/wb9 q 1\n/say oops",
            "/wb9 q 1\r#abcd",
            "/wb9 q 1\t#abcd",
            "/wb9 q 1\0#abcd",
            "/wb9 q 1\x7f#abcd",
        ] {
            assert!(
                matches!(validate_command_line(bad), Err(WbError::InvalidUplinkLine(_))),
                "expected InvalidUplinkLine for control char in {bad:?}"
            );
        }

        let too_long = format!("/wb9 {}", "a".repeat(MAX_COMMAND_BYTES - 4));
        assert_eq!(too_long.len(), MAX_COMMAND_BYTES + 1);
        assert!(matches!(
            validate_command_line(&too_long),
            Err(WbError::InvalidUplinkLine(_))
        ));
    }

    #[test]
    fn mock_injector_types_valid_command_in_8_char_chunks_and_submits() {
        let mut mock = MockInjector::new().with_method(InputMethod::Unicode);
        let cmd = "/wb9 q 42 fish.status #abcd";
        let mut checks = 0usize;

        mock.send_command_line(cmd, &mut || {
            checks += 1;
            true
        })
        .expect("valid /wb9 command should succeed");

        assert_eq!(mock.completed_commands(), &[cmd.to_string()]);
        assert_eq!(checks, 6);
        assert_eq!(
            mock.events(),
            vec![
                MockEvent::PressEnter,
                MockEvent::TypeChunk("/wb9 q 4".into()),
                MockEvent::TypeChunk("2 fish.s".into()),
                MockEvent::TypeChunk("tatus #a".into()),
                MockEvent::TypeChunk("bcd".into()),
                MockEvent::PressEnter,
            ]
        );
    }

    #[test]
    fn clipboard_paste_stages_pastes_submits_and_restores_user_text() {
        let mut mock = MockInjector::new().with_method(InputMethod::Clipboard);
        mock.set_clipboard_text(Some("user previous copy".into()));
        let cmd = "/wb9 c 4 demo:scan 2 CQEGB2JhdGNoZXMDBA #1234";

        mock.send_command_line(cmd, &mut || true)
            .expect("clipboard paste should succeed");

        assert_eq!(mock.completed_commands(), &[cmd.to_string()]);
        assert_eq!(mock.clipboard_text().as_deref(), Some("user previous copy"));
        assert_eq!(
            mock.events(),
            vec![
                MockEvent::PressEnter,
                MockEvent::StageClipboard(cmd.into()),
                MockEvent::PressPaste,
                MockEvent::PressEnter,
                MockEvent::RestoreClipboard(Some("user previous copy".into())),
            ]
        );
    }

    #[test]
    fn rich_clipboard_automatically_falls_back_to_unicode_without_touching_clipboard() {
        let mut mock = MockInjector::new().with_method(InputMethod::Clipboard);
        mock.set_clipboard_rich_content(true);
        let cmd = "/wb9 p 1 #1234";

        mock.send_command_line(cmd, &mut || true)
            .expect("rich clipboard must fall back cleanly to Unicode");

        assert_eq!(
            mock.events(),
            vec![
                MockEvent::PressEnter,
                MockEvent::TypeChunk("/wb9 p 1".into()),
                MockEvent::TypeChunk(" #1234".into()),
                MockEvent::PressEnter,
            ]
        );
    }

    #[test]
    fn closed_loop_chat_probe_aborts_before_paste_if_chat_never_opens() {
        let chat_open = Arc::new(AtomicBool::new(false));
        let probe_flag = Arc::clone(&chat_open);
        let probe: ChatStateProbe = Arc::new(move || Some(probe_flag.load(Ordering::Acquire)));

        let mut mock = MockInjector::new()
            .with_method(InputMethod::Clipboard)
            .with_chat_probe(Some(probe));

        let err = mock
            .send_command_line("/wb9 q 1 demo:ping ~ #1234", &mut || true)
            .expect_err("must abort when CHAT_OPEN never becomes true");
        assert!(matches!(err, WbError::UplinkAborted(_)));
        // Must ONLY have pressed Enter to attempt open — NEVER sent Ctrl+V / Cmd+V!
        assert_eq!(mock.events(), vec![MockEvent::PressEnter]);
    }

    #[test]
    fn mid_flight_focus_loss_aborts_immediately_without_enter_or_escape() {
        let mut mock = MockInjector::new().with_method(InputMethod::Unicode);
        let cmd = "/wb9 q 42 fish.status #abcd";
        let mut checks = 0usize;

        let err = mock
            .send_command_line(cmd, &mut || {
                checks += 1;
                checks <= 3
            })
            .expect_err("lost focus must abort mid-flight");

        assert!(matches!(err, WbError::UplinkAborted(_)));
        assert!(mock.completed_commands().is_empty());
        assert_eq!(
            mock.events(),
            vec![
                MockEvent::PressEnter,
                MockEvent::TypeChunk("/wb9 q 4".into()),
                MockEvent::TypeChunk("2 fish.s".into()),
            ]
        );
        assert!(!mock.events().contains(&MockEvent::PressEscape));
    }

    #[test]
    fn abort_before_final_submit_never_presses_second_enter() {
        let mut mock = MockInjector::new().with_method(InputMethod::Unicode);
        let cmd = "/wb9 p 1 #1234";
        let mut checks = 0usize;

        let err = mock
            .send_command_line(cmd, &mut || {
                checks += 1;
                checks <= 3
            })
            .expect_err("must abort before submit Enter");

        assert!(matches!(err, WbError::UplinkAborted(_)));
        assert_eq!(
            mock.events(),
            vec![
                MockEvent::PressEnter,
                MockEvent::TypeChunk("/wb9 p 1".into()),
                MockEvent::TypeChunk(" #1234".into()),
            ]
        );
    }

    #[test]
    fn click_validation_window_match_and_execution() {
        let rect = sample_rect();
        let mut mock = MockInjector::new().with_client_rect(rect);

        for (xr, yr) in [
            (0.0, 0.5),
            (1.0, 0.5),
            (-0.1, 0.5),
            (0.5, 0.0),
            (0.5, 1.0),
            (f32::NAN, 0.5),
            (0.5, f32::INFINITY),
        ] {
            let err = mock
                .click_client_ratio(
                    ClickTarget {
                        x_ratio: xr,
                        y_ratio: yr,
                        expected_client_rect: rect,
                    },
                    &mut || true,
                )
                .expect_err("out-of-range click ratio must fail");
            assert!(matches!(err, WbError::InvalidUplinkLine(_)));
        }
        assert!(mock.events().is_empty());

        let resized = Region {
            width: 1280,
            height: 720,
            ..rect
        };
        let err = mock
            .click_client_ratio(
                ClickTarget {
                    x_ratio: 0.5,
                    y_ratio: 0.5,
                    expected_client_rect: resized,
                },
                &mut || true,
            )
            .expect_err("mismatched window rect must abort click");
        assert!(matches!(err, WbError::UplinkAborted(_)));
        assert!(mock.events().is_empty());

        let err = mock
            .click_client_ratio(
                ClickTarget {
                    x_ratio: 0.5,
                    y_ratio: 0.5,
                    expected_client_rect: rect,
                },
                &mut || false,
            )
            .expect_err("unready target must abort click");
        assert!(matches!(err, WbError::UplinkAborted(_)));
        assert!(mock.events().is_empty());

        let target = ClickTarget {
            x_ratio: 0.25,
            y_ratio: 0.5,
            expected_client_rect: rect,
        };
        mock.click_client_ratio(target, &mut || true)
            .expect("valid click should succeed");
        assert_eq!(mock.completed_clicks(), &[target]);
        assert_eq!(
            mock.events(),
            vec![
                MockEvent::MoveCursor {
                    x: 100 + 400,
                    y: 200 + 450,
                },
                MockEvent::MouseLeftDown,
                MockEvent::MouseLeftUp,
            ]
        );
    }

    #[test]
    fn kill_switch_aborts_both_command_and_click_paths() {
        let rect = sample_rect();
        let mut mock = MockInjector::new().with_client_rect(rect);

        mock.set_kill_switch(true);
        assert!(mock.is_kill_switch_pressed());
        let err = mock
            .send_command_line("/wb9 q 1 test #1234", &mut || true)
            .expect_err("kill switch must block command");
        assert!(matches!(err, WbError::UplinkAborted(_)));
        assert!(mock.events().is_empty());

        let err = mock
            .click_client_ratio(
                ClickTarget {
                    x_ratio: 0.5,
                    y_ratio: 0.5,
                    expected_client_rect: rect,
                },
                &mut || true,
            )
            .expect_err("kill switch must block click");
        assert!(matches!(err, WbError::UplinkAborted(_)));
        assert!(mock.events().is_empty());

        mock.set_kill_switch(false);
        mock.arm_kill_switch_on_chunk(Some(1));
        let err = mock
            .send_command_line("/wb9 q 42 fish.status #abcd", &mut || true)
            .expect_err("mid-flight kill switch must abort");
        assert!(matches!(err, WbError::UplinkAborted(_)));
        assert_eq!(
            mock.events(),
            vec![
                MockEvent::PressEnter,
                MockEvent::TypeChunk("/wb9 q 4".into()),
                MockEvent::PressEscape,
            ]
        );

        mock.clear();
        mock.set_kill_switch(false);
        mock.arm_kill_switch_on_chunk(Some(1));
        let mut checks = 0usize;
        let err = mock
            .send_command_line("/wb9 q 42 fish.status #abcd", &mut || {
                checks += 1;
                checks <= 2
            })
            .expect_err("mid-flight kill switch + focus loss must abort");
        assert!(matches!(err, WbError::UplinkAborted(_)));
        assert_eq!(
            mock.events(),
            vec![
                MockEvent::PressEnter,
                MockEvent::TypeChunk("/wb9 q 4".into()),
            ]
        );
        assert!(!mock.events().contains(&MockEvent::PressEscape));
    }

    #[test]
    fn permission_denied_is_surfaced_without_injecting_events() {
        let mut mock = MockInjector::new();
        mock.set_permission_denied(Some("Accessibility".into()));

        let err = mock
            .send_command_line("/wb9 q 1 a #0000", &mut || true)
            .expect_err("permission denied must fail");
        assert!(matches!(err, WbError::PermissionDenied(ref s) if s == "Accessibility"));
        assert!(mock.events().is_empty());
    }

    #[test]
    fn default_platform_injector_constructs_and_enforces_validation() {
        let mut injector = create_default_injector().expect("default injector should construct");
        let err = injector
            .send_command_line("/say should never send", &mut || true)
            .expect_err("platform injector must enforce /wb9 allowlist");
        assert!(matches!(err, WbError::InvalidUplinkLine(_)));
    }

    #[test]
    fn press_key_enforces_allowlist_forbids_dangerous_combos_and_releases_modifiers() {
        use wb_types::input::{KeyModifier, KeyPressSpec};

        let mut mock = MockInjector::new();

        // 1. Forbidden keys & dangerous OS combos MUST be rejected without injecting anything.
        for bad in [
            KeyPressSpec { key: "f10".into(), modifiers: vec![], hold_ms: 35 },
            KeyPressSpec { key: "lwin".into(), modifiers: vec![], hold_ms: 35 },
            KeyPressSpec { key: "f4".into(), modifiers: vec![KeyModifier::Alt], hold_ms: 35 },
            KeyPressSpec { key: "tab".into(), modifiers: vec![KeyModifier::Alt], hold_ms: 35 },
            KeyPressSpec { key: "esc".into(), modifiers: vec![KeyModifier::Alt], hold_ms: 35 },
            KeyPressSpec { key: "escape".into(), modifiers: vec![KeyModifier::Ctrl], hold_ms: 35 },
            KeyPressSpec {
                key: "delete".into(),
                modifiers: vec![KeyModifier::Ctrl, KeyModifier::Alt],
                hold_ms: 35,
            },
            KeyPressSpec { key: "1".into(), modifiers: vec![], hold_ms: 999 },
        ] {
            let err = mock
                .press_key(&bad, &mut || true)
                .expect_err("dangerous/invalid key spec must fail");
            assert!(
                matches!(err, WbError::InvalidUplinkLine(_)),
                "expected InvalidUplinkLine for {bad:?}, got {err:?}"
            );
        }
        assert!(mock.events().is_empty());

        // 2. Valid Shift+Ctrl+1 presses modifiers in deterministic order, presses & releases key,
        //    and releases modifiers in exact reverse order.
        let spec = KeyPressSpec {
            key: "1".into(),
            modifiers: vec![KeyModifier::Ctrl, KeyModifier::Shift, KeyModifier::Ctrl],
            hold_ms: 35,
        };
        mock.press_key(&spec, &mut || true)
            .expect("valid key press must succeed");
        assert_eq!(
            mock.events(),
            vec![
                MockEvent::ModifierDown(KeyModifier::Shift),
                MockEvent::ModifierDown(KeyModifier::Ctrl),
                MockEvent::KeyDown("1".into()),
                MockEvent::KeyUp("1".into()),
                MockEvent::ModifierUp(KeyModifier::Ctrl),
                MockEvent::ModifierUp(KeyModifier::Shift),
            ]
        );
        assert_eq!(mock.completed_keys().len(), 1);

        // 3. Focus loss right after pressing modifiers MUST abort AND release modifiers via RAII!
        mock.clear();
        let mut checks = 0usize;
        let err = mock
            .press_key(&spec, &mut || {
                checks += 1;
                checks == 1 // true before modifiers, false before key down
            })
            .expect_err("focus loss before key down must abort");
        assert!(matches!(err, WbError::UplinkAborted(_)));
        assert_eq!(
            mock.events(),
            vec![
                MockEvent::ModifierDown(KeyModifier::Shift),
                MockEvent::ModifierDown(KeyModifier::Ctrl),
                MockEvent::ModifierUp(KeyModifier::Ctrl),
                MockEvent::ModifierUp(KeyModifier::Shift),
            ]
        );
    }
}
