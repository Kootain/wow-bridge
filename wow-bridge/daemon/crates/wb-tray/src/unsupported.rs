use std::sync::mpsc::Receiver;

use wb_types::tray::{TrayCommand, TrayController, TraySnapshot};
use wb_types::{WbError, WbResult};

pub struct NativeTray {
    _private: (),
}

impl TrayController for NativeTray {
    fn update(&mut self, _snapshot: TraySnapshot) -> WbResult<()> {
        Err(unsupported())
    }

    fn shutdown(&mut self) {}
}

pub struct NativeTrayLoop {
    _private: (),
}

impl NativeTrayLoop {
    pub fn run(self) -> WbResult<()> {
        Err(unsupported())
    }
}

/// `HeadlessTray` is available when native tray icons are unsupported.
pub fn create_native_tray() -> WbResult<(NativeTray, NativeTrayLoop, Receiver<TrayCommand>)> {
    Err(unsupported())
}

fn unsupported() -> WbError {
    WbError::UnsupportedPlatform("native tray is available on Windows and macOS".into())
}
