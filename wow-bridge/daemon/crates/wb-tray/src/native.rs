use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use wb_types::input::UplinkMode;
use wb_types::tray::{TrayCommand, TrayController, TrayIconState, TraySnapshot};
use wb_types::{WbError, WbResult};
use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::window::WindowId;

use crate::presentation::TrayPresentation;
use crate::{render_icon, ICON_SIZE};

const ACTION_PREFIX: &str = "wb-tray.";
const INTERACTIVE: &str = "wb-tray.interactive";
const FOCUS: &str = "wb-tray.focus-on-command";
const PAUSE: &str = "wb-tray.pause";
const RELOCATE: &str = "wb-tray.relocate";
const SYNC: &str = "wb-tray.sync";
const OPEN_LOGS: &str = "wb-tray.open-logs";
const QUIT: &str = "wb-tray.quit";
const ERROR_POSITION: usize = 3;

enum TrayEvent {
    Snapshot(TrayPresentation),
    Menu(MenuEvent),
    Shutdown,
}

/// A sendable controller for the daemon worker. Dropping it closes the tray loop.
pub struct NativeTray {
    proxy: Option<EventLoopProxy<TrayEvent>>,
    last_queued: TrayPresentation,
}

impl TrayController for NativeTray {
    fn update(&mut self, snapshot: TraySnapshot) -> WbResult<()> {
        let proxy = self
            .proxy
            .as_ref()
            .ok_or_else(|| tray_error("tray controller has shut down"))?;
        if let Some(next) = self.last_queued.changes(&snapshot) {
            proxy
                .send_event(TrayEvent::Snapshot(next.clone()))
                .map_err(|_| tray_error("tray event loop has closed"))?;
            self.last_queued = next;
        }
        Ok(())
    }

    fn shutdown(&mut self) {
        if let Some(proxy) = self.proxy.take() {
            let _ = proxy.send_event(TrayEvent::Shutdown);
        }
    }
}

impl Drop for NativeTray {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The native event loop, owned by the thread that creates the tray.
pub struct NativeTrayLoop {
    event_loop: EventLoop<TrayEvent>,
    commands: Sender<TrayCommand>,
}

impl NativeTrayLoop {
    /// Runs until the controller shuts down or the native UI reports an error.
    pub fn run(self) -> WbResult<()> {
        let proxy = self.event_loop.create_proxy();
        let previous = MenuEvent::set_event_handler(None);
        let forward = previous.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |event| {
            if event.id().as_ref().starts_with(ACTION_PREFIX) {
                let _ = proxy.send_event(TrayEvent::Menu(event));
            } else if let Some(handler) = &forward {
                handler(event);
            }
        })));

        let mut app = TrayApp {
            commands: self.commands,
            ui: None,
            error: None,
        };
        let result = self.event_loop.run_app(&mut app).map_err(tray_error);
        MenuEvent::set_event_handler(previous);
        result?;
        app.error.map_or(Ok(()), Err)
    }
}

/// Creates the controller, UI loop and channel receiving user menu commands.
///
/// Create one native tray per process and run the loop on the creating thread.
/// On macOS this must be the main thread. The controller and command receiver
/// can be moved to a daemon worker. The daemon applies commands and sends its
/// resulting state back as snapshots.
pub fn create_native_tray() -> WbResult<(NativeTray, NativeTrayLoop, Receiver<TrayCommand>)> {
    let mut builder = EventLoop::<TrayEvent>::with_user_event();
    #[cfg(target_os = "windows")]
    {
        use winit::platform::windows::EventLoopBuilderExtWindows;

        builder.with_any_thread(true);
    }
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};

        if objc2::MainThreadMarker::new().is_none() {
            return Err(tray_error("create the macOS tray on the main thread"));
        }
        builder
            .with_activation_policy(ActivationPolicy::Accessory)
            .with_default_menu(false)
            .with_activate_ignoring_other_apps(false);
    }
    let event_loop = builder.build().map_err(tray_error)?;
    let controller = NativeTray {
        proxy: Some(event_loop.create_proxy()),
        last_queued: TrayPresentation::new(&TraySnapshot::default()),
    };
    let (commands, receiver) = mpsc::channel();
    Ok((
        controller,
        NativeTrayLoop {
            event_loop,
            commands,
        },
        receiver,
    ))
}

struct TrayApp {
    commands: Sender<TrayCommand>,
    ui: Option<TrayUi>,
    error: Option<WbError>,
}

impl ApplicationHandler<TrayEvent> for TrayApp {
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        if cause == StartCause::Init {
            match TrayUi::new(TrayPresentation::new(&TraySnapshot::default())) {
                Ok(ui) => self.ui = Some(ui),
                Err(error) => {
                    self.error = Some(error);
                    event_loop.exit();
                }
            }
        }
    }

    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        _event: WindowEvent,
    ) {
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: TrayEvent) {
        match (&mut self.ui, event) {
            (_, TrayEvent::Shutdown) => event_loop.exit(),
            (Some(ui), TrayEvent::Snapshot(next)) => {
                if let Err(error) = ui.update(next) {
                    self.error = Some(error);
                    event_loop.exit();
                }
            }
            (Some(ui), TrayEvent::Menu(event)) => {
                if let Some(command) = ui.command(event.id().as_ref()) {
                    tracing::debug!(?command, "Tray menu command");
                    if self.commands.send(command).is_err() {
                        event_loop.exit();
                    }
                }
            }
            (None, _) => {}
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.ui.take();
    }
}

struct TrayUi {
    icon: TrayIcon,
    menu: Menu,
    status: MenuItem,
    lanes: MenuItem,
    clients: MenuItem,
    last_error: MenuItem,
    pause: MenuItem,
    interactive: CheckMenuItem,
    focus: CheckMenuItem,
    current: TrayPresentation,
}

impl TrayUi {
    fn new(current: TrayPresentation) -> WbResult<Self> {
        let view = &current.menu;
        let menu = Menu::new();
        let status = MenuItem::new(native_text(&view.status), false, None);
        let lanes = MenuItem::new(native_text(&view.lanes), false, None);
        let clients = MenuItem::new(native_text(&view.clients), false, None);
        let last_error = MenuItem::new("", false, None);
        let pause = MenuItem::with_id(PAUSE, view.pause_label, true, None);
        let interactive = CheckMenuItem::with_id(
            INTERACTIVE,
            "Allow Uplink Control (Interactive Mode)",
            true,
            view.interactive,
            None,
        );
        let focus = CheckMenuItem::with_id(
            FOCUS,
            "Focus WoW on Incoming Commands",
            true,
            view.focus_on_command,
            None,
        );
        menu.append_items(&[
            &status,
            &lanes,
            &clients,
            &PredefinedMenuItem::separator(),
            &interactive,
            &focus,
            &pause,
            &MenuItem::with_id(RELOCATE, "Force Relocate Matrix", true, None),
            &MenuItem::with_id(SYNC, "Sync Addon Manifest", true, None),
            &MenuItem::with_id(OPEN_LOGS, "Open Log Directory", true, None),
            &PredefinedMenuItem::separator(),
            &MenuItem::with_id(QUIT, "Quit wow-bridge", true, None),
        ])
        .map_err(tray_error)?;
        if let Some(error) = &view.last_error {
            last_error.set_text(native_text(error));
            menu.insert(&last_error, ERROR_POSITION)
                .map_err(tray_error)?;
        }

        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu.clone()))
            .with_tooltip("WoW Bridge")
            .with_icon(native_icon(current.icon)?)
            .build()
            .map_err(tray_error)?;
        Ok(Self {
            icon,
            menu,
            status,
            lanes,
            clients,
            last_error,
            pause,
            interactive,
            focus,
            current,
        })
    }

    fn update(&mut self, next: TrayPresentation) -> WbResult<()> {
        if self.current.icon != next.icon {
            self.icon
                .set_icon(Some(native_icon(next.icon)?))
                .map_err(tray_error)?;
        }
        let current = &self.current.menu;
        let view = &next.menu;
        if current.status != view.status {
            self.status.set_text(native_text(&view.status));
        }
        if current.lanes != view.lanes {
            self.lanes.set_text(native_text(&view.lanes));
        }
        if current.clients != view.clients {
            self.clients.set_text(native_text(&view.clients));
        }
        match (&current.last_error, &view.last_error) {
            (None, Some(new)) => {
                self.last_error.set_text(native_text(new));
                self.menu
                    .insert(&self.last_error, ERROR_POSITION)
                    .map_err(tray_error)?;
            }
            (Some(_), None) => self.menu.remove(&self.last_error).map_err(tray_error)?,
            (Some(old), Some(new)) if old != new => self.last_error.set_text(native_text(new)),
            _ => {}
        }
        if current.pause_label != view.pause_label {
            self.pause.set_text(view.pause_label);
        }
        if current.interactive != view.interactive {
            self.interactive.set_checked(view.interactive);
        }
        if current.focus_on_command != view.focus_on_command {
            self.focus.set_checked(view.focus_on_command);
        }
        self.current = next;
        Ok(())
    }

    fn command(&self, id: &str) -> Option<TrayCommand> {
        let interactive = self.current.menu.interactive;
        if id == INTERACTIVE {
            // Native menu activation toggles this item. Keep the displayed value
            // tied to the daemon's last confirmed mode until its next snapshot.
            self.interactive.set_checked(interactive);
        }
        let focus = self.current.menu.focus_on_command;
        if id == FOCUS {
            self.focus.set_checked(focus);
        }
        menu_command(id, interactive, focus)
    }
}

fn menu_command(id: &str, interactive: bool, focus: bool) -> Option<TrayCommand> {
    Some(match id {
        INTERACTIVE => TrayCommand::SetUplinkMode(if interactive {
            UplinkMode::ReadOnly
        } else {
            UplinkMode::Interactive
        }),
        FOCUS => TrayCommand::SetFocusOnCommand(!focus),
        PAUSE => TrayCommand::TogglePause,
        RELOCATE => TrayCommand::ForceRelocate,
        SYNC => TrayCommand::SyncManifest,
        OPEN_LOGS => TrayCommand::OpenLogs,
        QUIT => TrayCommand::Quit,
        _ => return None,
    })
}

fn native_text(text: &str) -> String {
    let cleaned = text.replace(['\r', '\n', '\t', '\0'], " ");
    #[cfg(target_os = "windows")]
    {
        cleaned.replace('&', "&&")
    }
    #[cfg(not(target_os = "windows"))]
    {
        cleaned
    }
}

fn native_icon(state: TrayIconState) -> WbResult<Icon> {
    Icon::from_rgba(render_icon(state), ICON_SIZE, ICON_SIZE).map_err(tray_error)
}

fn tray_error(error: impl std::fmt::Display) -> WbError {
    WbError::Tray(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_every_menu_action_to_its_daemon_command() {
        for (id, command) in [
            (
                INTERACTIVE,
                TrayCommand::SetUplinkMode(UplinkMode::Interactive),
            ),
            (FOCUS, TrayCommand::SetFocusOnCommand(true)),
            (PAUSE, TrayCommand::TogglePause),
            (RELOCATE, TrayCommand::ForceRelocate),
            (SYNC, TrayCommand::SyncManifest),
            (OPEN_LOGS, TrayCommand::OpenLogs),
            (QUIT, TrayCommand::Quit),
        ] {
            assert_eq!(menu_command(id, false, false), Some(command));
        }
        assert_eq!(
            menu_command(INTERACTIVE, true, false),
            Some(TrayCommand::SetUplinkMode(UplinkMode::ReadOnly))
        );
        assert_eq!(
            menu_command(FOCUS, true, true),
            Some(TrayCommand::SetFocusOnCommand(false))
        );
        assert_eq!(menu_command("other.menu", false, false), None);
    }
}
