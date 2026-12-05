use serde::{Deserialize, Serialize};

use crate::WbResult;

/// Default daemon window-title alternatives. macOS can also identify the game by bundle ID.
pub const DEFAULT_WINDOW_TITLE: &str = "World of Warcraft|魔兽世界";

/// Physical screen-space rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Region {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Region {
    pub fn right(&self) -> i32 {
        self.x + self.width as i32
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.height as i32
    }

    pub fn area(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    pub fn union(&self, other: &Region) -> Region {
        let min_x = self.x.min(other.x);
        let min_y = self.y.min(other.y);
        let max_x = self.right().max(other.right());
        let max_y = self.bottom().max(other.bottom());
        Region {
            x: min_x,
            y: min_y,
            width: (max_x - min_x).max(0) as u32,
            height: (max_y - min_y).max(0) as u32,
        }
    }
}

/// Tightly-packed row-major RGB24 image buffer (`data.len() == width * height * 3`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl RgbImage {
    pub fn new_filled(width: u32, height: u32, rgb: [u8; 3]) -> Self {
        let count = (width as usize) * (height as usize);
        let mut data = Vec::with_capacity(count * 3);
        for _ in 0..count {
            data.extend_from_slice(&rgb);
        }
        Self {
            width,
            height,
            data,
        }
    }

    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 3] {
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 3;
        [self.data[idx], self.data[idx + 1], self.data[idx + 2]]
    }

    #[inline]
    pub fn set_pixel(&mut self, x: u32, y: u32, rgb: [u8; 3]) {
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 3;
        self.data[idx] = rgb[0];
        self.data[idx + 1] = rgb[1];
        self.data[idx + 2] = rgb[2];
    }

    pub fn crop(&self, x: u32, y: u32, width: u32, height: u32) -> Option<RgbImage> {
        if x.checked_add(width)? > self.width || y.checked_add(height)? > self.height {
            return None;
        }
        let mut out = Vec::with_capacity((width as usize) * (height as usize) * 3);
        let stride = (self.width as usize) * 3;
        let row_bytes = (width as usize) * 3;
        let x_off = (x as usize) * 3;
        for row in 0..(height as usize) {
            let start = ((y as usize) + row) * stride + x_off;
            out.extend_from_slice(&self.data[start..start + row_bytes]);
        }
        Some(RgbImage {
            width,
            height,
            data: out,
        })
    }
}

/// Discovered WoW window geometry and foreground state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub title: String,
    pub client_rect: Region,
    pub is_foreground: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureBackendKind {
    Auto,
    Native,
    Synthetic,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureConfig {
    pub kind: CaptureBackendKind,
    pub monitor_index: usize,
    pub window_title: String,
    pub target_fps: f32,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            kind: CaptureBackendKind::Auto,
            monitor_index: 0,
            window_title: DEFAULT_WINDOW_TITLE.to_string(),
            target_fps: 60.0,
        }
    }
}

/// Contract implemented by `wb-capture` backends.
pub trait CaptureBackend: Send {
    fn backend_name(&self) -> &'static str;

    /// Capture either the full target monitor (`region = None`) or a physical pixel sub-ROI.
    fn grab(&mut self, region: Option<Region>) -> WbResult<RgbImage>;

    /// Expand the ROI during the current tick. Streaming backends can reuse the same frame.
    fn regrab(&mut self, region: Option<Region>) -> WbResult<RgbImage> {
        self.grab(region)
    }

    /// Ask the OS to activate the tracked game window. A successful request is
    /// asynchronous; callers must still verify foreground before sending input.
    fn request_foreground(&mut self) -> bool {
        false
    }

    /// Query the target game window geometry and foreground status if present.
    fn window_info(&mut self) -> WbResult<Option<WindowInfo>>;

    /// Select one candidate for beacon discovery. Its coordinate space stays selected
    /// for subsequent grabs until the next search attempt.
    fn next_search_target(&mut self) -> WbResult<Option<WindowInfo>> {
        self.window_info()
    }

    /// Physical pixel dimensions of the capture monitor/canvas.
    fn screen_size(&mut self) -> WbResult<(u32, u32)>;
}
