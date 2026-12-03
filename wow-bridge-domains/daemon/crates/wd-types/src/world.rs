use serde::{Deserialize, Serialize};

/// Decoded `world.zone` state from `State("domain.world", "zone")`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ZoneState {
    pub map_id: i64,
    pub zone: String,
    pub subzone: String,
    pub instance_name: String,
    pub instance_type: String,
    pub difficulty_id: i64,
    pub resting: bool,
    pub indoors: bool,
}

impl Default for ZoneState {
    fn default() -> Self {
        Self {
            map_id: 0,
            zone: String::new(),
            subzone: String::new(),
            instance_name: String::new(),
            instance_type: "none".to_string(),
            difficulty_id: 0,
            resting: false,
            indoors: false,
        }
    }
}

/// Decoded `world.nav` state from `State("domain.world", "nav")`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NavState {
    pub pos_x: Option<f64>,
    pub pos_y: Option<f64>,
    pub facing: Option<f64>,
    pub speed: f64,
    pub moving: bool,
    pub mounted: bool,
    pub flying: bool,
    pub skyriding: bool,
    pub swimming: bool,
    pub falling: bool,
}
