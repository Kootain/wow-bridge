use serde::{Deserialize, Serialize};

/// Type of a dynamic optical lane declared inside the fixed Control Beacon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum LaneType {
    Fast = 0,
    Data = 1,
    AuxRoi = 2,
}

impl LaneType {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Fast),
            1 => Some(Self::Data),
            2 => Some(Self::AuxRoi),
            _ => None,
        }
    }
}

/// Per-channel luminance quantization levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum QuantLevels {
    Four = 4,
    Eight = 8,
}

/// Descriptor for a single active dynamic optical lane (8 bytes on the wire).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LaneDescriptor {
    pub lane_id: u8,
    pub lane_type: LaneType,
    pub levels: QuantLevels,
    pub cell_px: u8,
    pub local_cal8: bool,
    pub offset_x_px: i16,
    pub offset_y_px: i16,
    pub cols: u8,
    pub rows: u8,
}

impl LaneDescriptor {
    /// Physical pixel width of this lane on screen.
    pub fn width_px(&self) -> u32 {
        u32::from(self.cols) * u32::from(self.cell_px)
    }

    /// Physical pixel height of this lane on screen.
    pub fn height_px(&self) -> u32 {
        u32::from(self.rows) * u32::from(self.cell_px)
    }
}

/// Bit flags carried inside byte 3 of the Control Beacon payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ControlFlags {
    pub active: bool,
    pub error: bool,
    pub toggle: bool,
    pub uplink_ready: bool,
    pub cmd_box_open: bool,
    pub chat_open: bool,
}

impl ControlFlags {
    pub fn to_byte(self) -> u8 {
        let mut b = 0u8;
        if self.active {
            b |= 0x80;
        }
        if self.error {
            b |= 0x40;
        }
        if self.toggle {
            b |= 0x20;
        }
        if self.uplink_ready {
            b |= 0x10;
        }
        if self.cmd_box_open {
            b |= 0x02;
        }
        if self.chat_open {
            b |= 0x01;
        }
        b
    }

    pub fn from_byte(b: u8) -> Self {
        Self {
            active: (b & 0x80) != 0,
            error: (b & 0x40) != 0,
            toggle: (b & 0x20) != 0,
            uplink_ready: (b & 0x10) != 0,
            cmd_box_open: (b & 0x02) != 0,
            chat_open: (b & 0x01) != 0,
        }
    }
}

/// Decoded fixed Control Beacon frame (`20 x 4` @ 4-level = 48 payload bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlBeacon {
    pub proto_ver: u8,
    pub flags: ControlFlags,
    pub epoch_id: u16,
    pub ctrl_seq: u16,
    pub layout_gen: u8,
    pub lanes: Vec<LaneDescriptor>,
}

/// Packet semantic kind inside the `DATA` Lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum PacketKind {
    Stream = 0,
    Event = 1,
    Response = 2,
    Publish = 3,
    Ctrl = 4,
    CallStreamChunk = 5,
}

impl PacketKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Stream),
            1 => Some(Self::Event),
            2 => Some(Self::Response),
            3 => Some(Self::Publish),
            4 => Some(Self::Ctrl),
            5 => Some(Self::CallStreamChunk),
            _ => None,
        }
    }
}

/// 4-level transmission priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Priority {
    Critical = 0,
    High = 1,
    Normal = 2,
    Low = 3,
}

impl Priority {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Critical),
            1 => Some(Self::High),
            2 => Some(Self::Normal),
            3 => Some(Self::Low),
            _ => None,
        }
    }
}

/// Payload encoding kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodecKind {
    Raw,
    #[serde(rename = "minipack")]
    MiniPack,
}

/// Stream delivery mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamMode {
    Ordered,
    Latest,
}

/// Unified status codes for `Query` / `Call` responses (wire + IPC).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseStatus {
    Ok,
    NoHandler,
    Unreadable,
    BadParams,
    Busy,
    Rejected,
    PendingClick,
    Expired,
    Failed,
    StreamFinal,
    UplinkDisabled,
    TimeoutUncertain,
}

impl ResponseStatus {
    pub fn from_wire_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Ok),
            1 => Some(Self::NoHandler),
            2 => Some(Self::Unreadable),
            3 => Some(Self::BadParams),
            4 => Some(Self::Busy),
            5 => Some(Self::Rejected),
            6 => Some(Self::PendingClick),
            7 => Some(Self::Expired),
            8 => Some(Self::Failed),
            9 => Some(Self::StreamFinal),
            _ => None,
        }
    }

    pub fn to_wire_u8(self) -> Option<u8> {
        match self {
            Self::Ok => Some(0),
            Self::NoHandler => Some(1),
            Self::Unreadable => Some(2),
            Self::BadParams => Some(3),
            Self::Busy => Some(4),
            Self::Rejected => Some(5),
            Self::PendingClick => Some(6),
            Self::Expired => Some(7),
            Self::Failed => Some(8),
            Self::StreamFinal => Some(9),
            Self::UplinkDisabled | Self::TimeoutUncertain => None,
        }
    }
}

/// Single named topic/slot registration announced in Manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestTopic {
    pub id: u8,
    pub name: String,
    pub codec: CodecKind,
    #[serde(default)]
    pub mode: Option<StreamMode>,
}

/// Registered WoW addon namespace announced in Manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestApp {
    pub id: u8,
    pub ns: String,
    pub version: u16,
    #[serde(default)]
    pub states: Vec<ManifestTopic>,
    #[serde(default)]
    pub events: Vec<ManifestTopic>,
    #[serde(default)]
    pub streams: Vec<ManifestTopic>,
    #[serde(default)]
    pub queries: Vec<ManifestTopic>,
    #[serde(default)]
    pub calls: Vec<ManifestTopic>,
}

/// Static physical bounding box of a registered Glyph Canvas module (pure geometry, zero game semantics).
/// Coordinates `(x, y)` are in physical pixels relative to the `AUX_ROI` top-left origin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestGlyphBox {
    pub key: String,
    pub mod_ids: Vec<String>,
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub field_count: u8,
    pub max_rows: u16,
}

/// Complete symbol manifest mapping compact numeric IDs to human-readable names.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ManifestSnapshot {
    pub epoch_id: u16,
    pub manifest_ver: u16,
    pub apps: Vec<ManifestApp>,
    #[serde(default)]
    pub glyph_boxes: Vec<ManifestGlyphBox>,
}
