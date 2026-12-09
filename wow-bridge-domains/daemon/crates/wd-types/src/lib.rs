//! Shared Layer 2 game domain types, Ext IPC protocol DTOs, and error codes.

pub mod auction;
pub mod combat;
pub mod combat_dispatch;
pub mod core;
pub mod error;
pub mod inventory;
pub mod protocol;
pub mod social;
pub mod world;

pub use auction::*;
pub use combat::*;
pub use combat_dispatch::*;
pub use core::*;
pub use error::{DomainError, DomainErrorCode};
pub use inventory::*;
pub use protocol::*;
pub use social::*;
pub use world::*;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn protocol_msgpack_named_roundtrip() {
        let req = DomainGetRequest {
            domain: "inventory".into(),
            capability: "items".into(),
            method: "bags.snapshot".into(),
            params: json!({"scope": "character", "limit": 50}),
            cache_policy: CachePolicy::Default,
            max_age_ms: Some(5000),
            timeout_ms: 10_000,
            auto_interactive: false,
            require_active: true,
        };
        let bytes = rmp_serde::to_vec_named(&req).expect("encode get req");
        let dec: DomainGetRequest = rmp_serde::from_slice(&bytes).expect("decode get req");
        assert_eq!(req, dec);

        let snap = DomainStatePayload {
            epoch_id: 7,
            rev: 42,
            updated_at_ns: 1_764_583_200_000_000_000,
            core: Some(CoreStateSection {
                hub: Some(HubState {
                    schema_ver: 1,
                    character: "Kootain".into(),
                    realm: "Illidan".into(),
                    combat: true,
                    ui: UiPanelsState {
                        ah: true,
                        ..UiPanelsState::default()
                    },
                    loaded_domains: vec!["combat".into(), "world".into()],
                    apps: [(
                        "demo.phase1".into(),
                        AppSummary {
                            state: "RUNNING".into(),
                            deps_ok: true,
                        },
                    )]
                    .into_iter()
                    .collect(),
                    active_caps: vec!["combat.vitals".into()],
                }),
                external_clients: Some(Vec::new()),
                write_lock: Some(WriteLockStatus::default()),
            }),
            combat: Some(CombatStateSection {
                vitals: Some(VitalsState {
                    combat: true,
                    player: UnitVitals {
                        hp: Some(100),
                        hp_max: Some(200),
                        power: Some(50),
                        power_max: Some(100),
                    },
                    available: true,
                    complete: true,
                    ..VitalsState::default()
                }),
                ..CombatStateSection::default()
            }),
            world: None,
            inventory: None,
            auction: None,
            social: None,
            removed: vec!["combat.auras".into()],
        };
        let snap_bytes = rmp_serde::to_vec_named(&snap).expect("encode snap");
        let snap_dec: DomainStatePayload =
            rmp_serde::from_slice(&snap_bytes).expect("decode snap");
        assert_eq!(snap, snap_dec);
        assert!(snap_dec.has_changes());

        assert_eq!(
            DomainErrorCode::CapabilityNotActive.as_str(),
            "CAPABILITY_NOT_ACTIVE"
        );
        assert_eq!(
            serde_json::to_string(&DomainErrorCode::TimeoutUncertain).unwrap(),
            "\"TIMEOUT_UNCERTAIN\""
        );
    }
}
