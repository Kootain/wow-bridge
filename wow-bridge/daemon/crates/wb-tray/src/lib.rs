//! Native Windows and macOS tray UI, with a headless controller for the daemon.

mod icons;
mod menu;
#[cfg(any(test, target_os = "windows", target_os = "macos"))]
mod presentation;

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod native;
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
#[path = "unsupported.rs"]
mod native;

pub use icons::{render_icon, ICON_SIZE};
pub use menu::{format_tray_summary, TrayMenuView};
pub use native::{create_native_tray, NativeTray, NativeTrayLoop};

use wb_types::tray::{TrayController, TraySnapshot};
use wb_types::WbResult;

/// A controller for `--no-tray` runs and hosts without a desktop session.
#[derive(Debug, Default)]
pub struct HeadlessTray;

impl TrayController for HeadlessTray {
    fn update(&mut self, _snapshot: TraySnapshot) -> WbResult<()> {
        Ok(())
    }

    fn shutdown(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use wb_types::tray::LockState;

    #[test]
    fn headless_controller_accepts_updates_and_repeated_shutdown() {
        let mut tray: Box<dyn TrayController> = Box::new(HeadlessTray);
        tray.update(TraySnapshot::default()).unwrap();
        tray.update(TraySnapshot {
            lock_state: LockState::Error,
            last_error: Some("capture unavailable".into()),
            ..TraySnapshot::default()
        })
        .unwrap();
        tray.shutdown();
        tray.shutdown();
    }
}
