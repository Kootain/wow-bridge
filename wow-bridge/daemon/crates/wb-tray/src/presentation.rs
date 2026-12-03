use wb_types::tray::{TrayIconState, TraySnapshot};

use crate::{format_tray_summary, TrayMenuView};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrayPresentation {
    pub(crate) icon: TrayIconState,
    pub(crate) menu: TrayMenuView,
}

impl TrayPresentation {
    pub(crate) fn new(snapshot: &TraySnapshot) -> Self {
        Self {
            icon: snapshot.icon_state(),
            menu: format_tray_summary(snapshot),
        }
    }

    pub(crate) fn changes(&self, snapshot: &TraySnapshot) -> Option<Self> {
        let next = Self::new(snapshot);
        (next != *self).then_some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wb_types::input::UplinkMode;
    use wb_types::tray::LockState;

    #[test]
    fn skips_updates_when_the_rendered_view_is_unchanged() {
        let original = TraySnapshot {
            lock_state: LockState::Locked,
            fps: 59.81,
            ..TraySnapshot::default()
        };
        let view = TrayPresentation::new(&original);
        assert!(view.changes(&original).is_none());

        let equivalent = TraySnapshot {
            frames_dropped: 17,
            foreground_ok: true,
            fps: 59.83,
            ..original.clone()
        };
        assert!(view.changes(&equivalent).is_none());

        let changed = view
            .changes(&TraySnapshot {
                fps: 58.2,
                ..original.clone()
            })
            .unwrap();
        assert_eq!(changed.icon, view.icon);
        assert_ne!(changed.menu.status, view.menu.status);

        let changed = view
            .changes(&TraySnapshot {
                uplink_mode: UplinkMode::Interactive,
                ..original
            })
            .unwrap();
        assert_eq!(changed.icon, TrayIconState::LockedInteractive);
        assert!(changed.menu.interactive);
    }
}
