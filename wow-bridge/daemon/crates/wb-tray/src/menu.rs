use wb_types::input::UplinkMode;
use wb_types::proto::{LaneDescriptor, LaneType};
use wb_types::tray::{LockState, TraySnapshot};

/// Rendered menu labels and controls derived from a daemon snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayMenuView {
    pub status: String,
    pub lanes: String,
    pub clients: String,
    pub last_error: Option<String>,
    pub pause_label: &'static str,
    pub interactive: bool,
    pub focus_on_command: bool,
}

pub fn format_tray_summary(snapshot: &TraySnapshot) -> TrayMenuView {
    let lock_state = match snapshot.lock_state {
        LockState::Idle => "Idle",
        LockState::Paused => "Paused",
        LockState::Searching => "Searching",
        LockState::Locked => "Locked",
        LockState::Error => "Error",
    };
    let status = format!(
        "{lock_state} | {:.1} FPS | CRC {:.1}% | {:.1} KB/s",
        snapshot.fps,
        snapshot.crc_pass_rate * 100.0,
        snapshot.kbps,
    );
    let lanes = if snapshot.active_lanes.is_empty() {
        "Lanes: Standby (Beacon only)".to_owned()
    } else {
        let active = snapshot
            .active_lanes
            .iter()
            .map(format_lane)
            .collect::<Vec<_>>()
            .join(" ");
        format!("Lanes: {active}")
    };
    let clients = if snapshot.clients.is_empty() {
        "Clients: 0".to_owned()
    } else {
        let names = snapshot
            .clients
            .iter()
            .map(|client| client.client_name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        format!("Clients: {} ({names})", snapshot.clients.len())
    };

    TrayMenuView {
        status,
        lanes,
        clients,
        last_error: snapshot
            .last_error
            .as_ref()
            .map(|error| format!("Error: {error}")),
        pause_label: if snapshot.lock_state == LockState::Paused {
            "Resume Capture"
        } else {
            "Pause Capture"
        },
        focus_on_command: snapshot.focus_on_command,
        interactive: snapshot.uplink_mode == UplinkMode::Interactive,
    }
}

fn format_lane(lane: &LaneDescriptor) -> String {
    let LaneDescriptor { cols, rows, .. } = *lane;
    match lane.lane_type {
        LaneType::Fast => format!("FAST({cols}x{rows})"),
        LaneType::Data => format!("DATA({cols}x{rows}@{}L)", lane.levels as u8),
        LaneType::AuxRoi => format!("AUX_ROI({cols}x{rows})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wb_types::proto::QuantLevels;
    use wb_types::tray::ConnectedClientInfo;

    #[test]
    fn formats_each_lock_state_and_uplink_mode() {
        let cases = [
            (LockState::Idle, "Idle", "Pause Capture"),
            (LockState::Paused, "Paused", "Resume Capture"),
            (LockState::Searching, "Searching", "Pause Capture"),
            (LockState::Locked, "Locked", "Pause Capture"),
            (LockState::Error, "Error", "Pause Capture"),
        ];

        for (lock_state, status, pause_label) in cases {
            for (uplink_mode, interactive) in [
                (UplinkMode::ReadOnly, false),
                (UplinkMode::Interactive, true),
            ] {
                let snapshot = TraySnapshot {
                    lock_state,
                    uplink_mode,
                    fps: 59.8,
                    crc_pass_rate: 0.999,
                    kbps: 12.4,
                    ..TraySnapshot::default()
                };
                let view = format_tray_summary(&snapshot);

                assert_eq!(
                    view.status,
                    format!("{status} | 59.8 FPS | CRC 99.9% | 12.4 KB/s")
                );
                assert_eq!(view.pause_label, pause_label);
                assert_eq!(view.interactive, interactive);
            }
        }
    }

    #[test]
    fn formats_active_lanes_clients_and_error() {
        let fast = LaneDescriptor {
            lane_id: 0,
            lane_type: LaneType::Fast,
            levels: QuantLevels::Four,
            cell_px: 4,
            local_cal8: false,
            offset_x_px: 0,
            offset_y_px: 0,
            cols: 16,
            rows: 4,
        };
        let snapshot = TraySnapshot {
            active_lanes: vec![
                fast,
                LaneDescriptor {
                    lane_id: 1,
                    lane_type: LaneType::Data,
                    cols: 48,
                    rows: 16,
                    ..fast
                },
                LaneDescriptor {
                    lane_id: 2,
                    lane_type: LaneType::AuxRoi,
                    cols: 32,
                    rows: 8,
                    ..fast
                },
            ],
            clients: vec![
                ConnectedClientInfo {
                    client_id: 1,
                    client_name: "wow-ah".to_owned(),
                    sdk_version: "0.1.0".to_owned(),
                    namespaces: vec!["wow.ah".to_owned()],
                },
                ConnectedClientInfo {
                    client_id: 2,
                    client_name: "finsher".to_owned(),
                    sdk_version: "0.1.0".to_owned(),
                    namespaces: vec!["wow.kit".to_owned()],
                },
            ],
            last_error: Some("Signal lost".to_owned()),
            ..TraySnapshot::default()
        };
        let view = format_tray_summary(&snapshot);

        assert_eq!(view.lanes, "Lanes: FAST(16x4) DATA(48x16@4L) AUX_ROI(32x8)");
        assert_eq!(view.clients, "Clients: 2 (wow-ah, finsher)");
        assert_eq!(view.last_error.as_deref(), Some("Error: Signal lost"));

        let mut snapshot = snapshot;
        snapshot.active_lanes[1].levels = QuantLevels::Eight;
        assert_eq!(
            format_tray_summary(&snapshot).lanes,
            "Lanes: FAST(16x4) DATA(48x16@8L) AUX_ROI(32x8)",
        );
    }

    #[test]
    fn formats_inactive_lanes_and_no_clients_and_hides_absent_error() {
        let view = format_tray_summary(&TraySnapshot::default());

        assert_eq!(view.lanes, "Lanes: Standby (Beacon only)");
        assert_eq!(view.clients, "Clients: 0");
        assert_eq!(view.last_error, None);
    }
}
