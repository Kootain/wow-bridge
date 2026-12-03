//! In-memory `SyntheticCapture` backend for deterministic offline testing,
//! Display P3 color-distortion stress tests, noise injection, and window-move simulation.

use std::collections::VecDeque;

use wb_types::capture::{CaptureBackend, Region, RgbImage, WindowInfo};
use wb_types::{WbError, WbResult};

/// Optical distortion parameters applied when compositing a test frame onto `SyntheticCapture`.
#[derive(Debug, Clone, Copy)]
pub struct OpticalDistortion {
    /// Gamma exponent (`1.0` = identity).
    pub gamma: f32,
    /// Linear-light 3×3 color mixing matrix (simulates macOS Display P3 / ICC cross-channel mixing).
    pub color_matrix_3x3: [[f32; 3]; 3],
    /// Gaussian noise standard deviation in 0..255 sRGB units (`0.0` = noiseless).
    pub noise_std: f32,
    /// Deterministic PRNG seed for noise generation.
    pub noise_seed: u64,
}

impl Default for OpticalDistortion {
    fn default() -> Self {
        Self {
            gamma: 1.0,
            color_matrix_3x3: [
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
            ],
            noise_std: 0.0,
            noise_seed: 0x5EED_CAFE_1234_5678,
        }
    }
}

impl OpticalDistortion {
    /// Realistic macOS Display P3 + slight gamma shift preset.
    pub fn display_p3_preset() -> Self {
        Self {
            gamma: 1.12,
            color_matrix_3x3: [
                [0.86, 0.12, 0.02],
                [0.04, 0.90, 0.06],
                [0.01, 0.08, 0.91],
            ],
            noise_std: 1.5,
            noise_seed: 42,
        }
    }
}

/// Deterministic xorshift64* PRNG + Box-Muller Gaussian helper (zero external rand dependency).
struct FastRng(u64);

impl FastRng {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed })
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    #[inline]
    fn next_f32_open(&mut self) -> f32 {
        let v = (self.next_u64() >> 40) as f32 / ((1u32 << 24) as f32);
        v.clamp(1e-7, 1.0 - 1e-7)
    }

    #[inline]
    fn next_gaussian(&mut self) -> f32 {
        let u1 = self.next_f32_open();
        let u2 = self.next_f32_open();
        (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
    }
}

#[inline]
fn srgb_to_lin(v: u8) -> f32 {
    let x = f32::from(v) / 255.0;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn lin_to_srgb(x: f32) -> f32 {
    let c = x.clamp(0.0, 1.0);
    let s = if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    s * 255.0
}

/// In-memory synthetic screen/window capture backend.
pub struct SyntheticCapture {
    width: u32,
    height: u32,
    window_title: String,
    window_rect: Region,
    is_foreground: bool,
    window_present: bool,
    queue: VecDeque<RgbImage>,
    last_frame: RgbImage,
}

impl SyntheticCapture {
    pub fn new(width: u32, height: u32) -> Self {
        let bg = RgbImage::new_filled(width, height, [20, 24, 30]);
        Self {
            width,
            height,
            window_title: "World of Warcraft".to_string(),
            window_rect: Region {
                x: 0,
                y: 0,
                width,
                height,
            },
            is_foreground: true,
            window_present: true,
            queue: VecDeque::new(),
            last_frame: bg,
        }
    }

    pub fn set_window_rect(&mut self, rect: Region) {
        self.window_rect = rect;
    }

    pub fn set_foreground(&mut self, fg: bool) {
        self.is_foreground = fg;
    }

    pub fn set_window_present(&mut self, present: bool) {
        self.window_present = present;
    }

    pub fn push_raw_frame(&mut self, frame: RgbImage) {
        self.queue.push_back(frame);
    }

    /// Composite one or more sub-images `(offset_x, offset_y, image)` onto a fresh desktop canvas
    /// and apply optional optical distortions.
    pub fn push_composited(
        &mut self,
        layers: &[(u32, u32, &RgbImage)],
        distortion: OpticalDistortion,
    ) {
        let mut canvas = RgbImage::new_filled(self.width, self.height, [20, 24, 30]);
        for &(ox, oy, img) in layers {
            for y in 0..img.height {
                let dy = oy + y;
                if dy >= self.height {
                    break;
                }
                for x in 0..img.width {
                    let dx = ox + x;
                    if dx >= self.width {
                        break;
                    }
                    canvas.set_pixel(dx, dy, img.pixel(x, y));
                }
            }
        }
        apply_distortion(&mut canvas, distortion);
        self.queue.push_back(canvas);
    }

    pub fn queued_len(&self) -> usize {
        self.queue.len()
    }
}

pub fn apply_distortion(img: &mut RgbImage, d: OpticalDistortion) {
    let is_identity_mat = d.color_matrix_3x3 == [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let need_gamma = (d.gamma - 1.0).abs() > 1e-4;
    let need_noise = d.noise_std > 0.0;
    if is_identity_mat && !need_gamma && !need_noise {
        return;
    }

    let mut rng = FastRng::new(d.noise_seed);
    let m = d.color_matrix_3x3;
    let (pixels, _) = img.data.as_chunks_mut::<3>();
    for px in pixels {
        let mut r = f32::from(px[0]);
        let mut g = f32::from(px[1]);
        let mut b = f32::from(px[2]);

        if !is_identity_mat {
            let lr = srgb_to_lin(px[0]);
            let lg = srgb_to_lin(px[1]);
            let lb = srgb_to_lin(px[2]);
            let nr = m[0][0] * lr + m[0][1] * lg + m[0][2] * lb;
            let ng = m[1][0] * lr + m[1][1] * lg + m[1][2] * lb;
            let nb = m[2][0] * lr + m[2][1] * lg + m[2][2] * lb;
            r = lin_to_srgb(nr);
            g = lin_to_srgb(ng);
            b = lin_to_srgb(nb);
        }

        if need_gamma {
            r = 255.0 * (r / 255.0).clamp(0.0, 1.0).powf(d.gamma);
            g = 255.0 * (g / 255.0).clamp(0.0, 1.0).powf(d.gamma);
            b = 255.0 * (b / 255.0).clamp(0.0, 1.0).powf(d.gamma);
        }

        if need_noise {
            r += rng.next_gaussian() * d.noise_std;
            g += rng.next_gaussian() * d.noise_std;
            b += rng.next_gaussian() * d.noise_std;
        }

        px[0] = r.clamp(0.0, 255.0).round() as u8;
        px[1] = g.clamp(0.0, 255.0).round() as u8;
        px[2] = b.clamp(0.0, 255.0).round() as u8;
    }
}

impl CaptureBackend for SyntheticCapture {
    fn backend_name(&self) -> &'static str {
        "synthetic"
    }

    fn grab(&mut self, region: Option<Region>) -> WbResult<RgbImage> {
        if let Some(next) = self.queue.pop_front() {
            self.last_frame = next;
        }
        match region {
            None => Ok(self.last_frame.clone()),
            Some(r) => {
                if r.x < 0 || r.y < 0 || r.width == 0 || r.height == 0 {
                    return Err(WbError::CaptureOutOfBounds(format!(
                        "invalid region {r:?} on {}x{}",
                        self.last_frame.width, self.last_frame.height
                    )));
                }
                self.last_frame
                    .crop(r.x as u32, r.y as u32, r.width, r.height)
                    .ok_or_else(|| {
                        WbError::CaptureOutOfBounds(format!(
                            "region {r:?} exceeds canvas {}x{}",
                            self.last_frame.width, self.last_frame.height
                        ))
                    })
            }
        }
    }

    fn window_info(&mut self) -> WbResult<Option<WindowInfo>> {
        if !self.window_present {
            return Ok(None);
        }
        Ok(Some(WindowInfo {
            title: self.window_title.clone(),
            client_rect: self.window_rect,
            is_foreground: self.is_foreground,
        }))
    }

    fn screen_size(&mut self) -> WbResult<(u32, u32)> {
        Ok((self.width, self.height))
    }
}
