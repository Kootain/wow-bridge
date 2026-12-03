//! Optical PHY: Control Beacon auto-locator, sRGB->Linear 3x3 ICC color matrix inversion,
//! dynamic lane cell sampling, modulation (for tests/vectors), and 4/8-level demodulation.

use wb_types::capture::RgbImage;
use wb_types::proto::{ControlBeacon, LaneDescriptor, QuantLevels};
use wb_types::{WbError, WbResult};

use crate::frame::{decode_control_beacon, encode_control_beacon, BEACON_PAYLOAD_BYTES};

pub const BEACON_COLS: usize = 20;
pub const BEACON_ROWS: usize = 4;

pub const LEVELS_4: [u8; 4] = [0, 85, 170, 255];
pub const LEVELS_8: [u8; 8] = [0, 36, 73, 109, 146, 182, 219, 255];

pub const ANCHOR_TL: [[u8; 3]; 2] = [[255, 0, 255], [0, 255, 255]];
pub const ANCHOR_TR: [[u8; 3]; 2] = [[255, 255, 0], [0, 0, 255]];
pub const ANCHOR_BL: [[u8; 3]; 2] = [[0, 255, 0], [255, 0, 0]];
pub const ANCHOR_BR: [[u8; 3]; 2] = [[255, 255, 255], [255, 0, 255]];

/// Ordered 65 data cell (col, row) coordinates inside the fixed 20x4 Control Beacon.
pub fn beacon_data_coords() -> [(usize, usize); 65] {
    let mut coords = [(0usize, 0usize); 65];
    let mut idx = 0;
    for c in 6..=17 {
        coords[idx] = (c, 0);
        idx += 1;
    }
    for c in 0..20 {
        coords[idx] = (c, 1);
        idx += 1;
    }
    for c in 0..20 {
        coords[idx] = (c, 2);
        idx += 1;
    }
    for c in 5..=17 {
        coords[idx] = (c, 3);
        idx += 1;
    }
    coords
}

#[inline]
fn srgb_to_linear_chan(v: f32) -> f32 {
    let x = (v / 255.0).clamp(0.0, 1.0);
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb_chan(lin: f32) -> f32 {
    let x = lin.clamp(0.0, 1.0);
    let s = if x <= 0.0031308 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    s * 255.0
}

fn srgb_to_linear(rgb: [f32; 3]) -> [f32; 3] {
    [
        srgb_to_linear_chan(rgb[0]),
        srgb_to_linear_chan(rgb[1]),
        srgb_to_linear_chan(rgb[2]),
    ]
}

fn linear_to_srgb(lin: [f32; 3]) -> [f32; 3] {
    [
        linear_to_srgb_chan(lin[0]),
        linear_to_srgb_chan(lin[1]),
        linear_to_srgb_chan(lin[2]),
    ]
}

fn invert_3x3(m: [[f64; 3]; 3]) -> Option<[[f32; 3]; 3]> {
    let a = m[0][0];
    let b = m[0][1];
    let c = m[0][2];
    let d = m[1][0];
    let e = m[1][1];
    let f = m[1][2];
    let g = m[2][0];
    let h = m[2][1];
    let i = m[2][2];

    let c00 = e * i - f * h;
    let c01 = -(d * i - f * g);
    let c02 = d * h - e * g;
    let det = a * c00 + b * c01 + c * c02;
    if det.abs() < 0.25 {
        return None;
    }
    let inv_det = 1.0 / det;
    Some([
        [
            (c00 * inv_det) as f32,
            (-(b * i - c * h) * inv_det) as f32,
            ((b * f - c * e) * inv_det) as f32,
        ],
        [
            (c01 * inv_det) as f32,
            ((a * i - c * g) * inv_det) as f32,
            (-(a * f - c * d) * inv_det) as f32,
        ],
        [
            (c02 * inv_det) as f32,
            (-(a * h - b * g) * inv_det) as f32,
            ((a * e - b * d) * inv_det) as f32,
        ],
    ])
}

/// Per-frame adaptive color calibration extracted from the fixed Control Beacon.
#[derive(Debug, Clone)]
pub struct ColorCalibration {
    inv_gamma: f32,
    k_lin: [f32; 3],
    mat_inv: Option<[[f32; 3]; 3]>,
    pub cal4: [[f32; 3]; 4],
}

fn estimate_inv_gamma(gray4: [[f32; 3]; 4]) -> f32 {
    let mut sum = 0.0f32;
    let mut count = 0.0f32;
    // Neutral gray patches (85/255 and 170/255) are invariant under row-normalized 3x3 ICC matrices,
    // so they directly measure any post-matrix display/game gamma exponent.
    for (idx, expected) in [(1usize, 85.0f32 / 255.0), (2usize, 170.0f32 / 255.0)] {
        let obs = ((gray4[idx][0] + gray4[idx][1] + gray4[idx][2]) / 3.0) / 255.0;
        let obs_w = ((gray4[3][0] + gray4[3][1] + gray4[3][2]) / 3.0) / 255.0;
        if obs > 0.02 && obs < 0.98 && obs_w > 0.5 {
            let norm_obs = (obs / obs_w).clamp(0.02, 0.98);
            let gamma = norm_obs.ln() / expected.ln();
            if (0.5..=2.2).contains(&gamma) {
                sum += gamma;
                count += 1.0;
            }
        }
    }
    if count > 0.0 {
        1.0 / (sum / count)
    } else {
        1.0
    }
}

#[inline]
fn undo_gamma(rgb: [f32; 3], inv_gamma: f32) -> [f32; 3] {
    if (inv_gamma - 1.0).abs() < 0.01 {
        return rgb;
    }
    [
        255.0 * (rgb[0] / 255.0).clamp(0.0, 1.0).powf(inv_gamma),
        255.0 * (rgb[1] / 255.0).clamp(0.0, 1.0).powf(inv_gamma),
        255.0 * (rgb[2] / 255.0).clamp(0.0, 1.0).powf(inv_gamma),
    ]
}

impl ColorCalibration {
    pub fn from_patches(
        black: [f32; 3],
        gray4: [[f32; 3]; 4],
        red: [f32; 3],
        green: [f32; 3],
        blue: [f32; 3],
    ) -> Self {
        let inv_gamma = estimate_inv_gamma(gray4);
        let k_lin = srgb_to_linear(undo_gamma(black, inv_gamma));
        let r_lin = srgb_to_linear(undo_gamma(red, inv_gamma));
        let g_lin = srgb_to_linear(undo_gamma(green, inv_gamma));
        let b_lin = srgb_to_linear(undo_gamma(blue, inv_gamma));
        // Column matrix [R-K, G-K, B-K]
        let m = [
            [
                f64::from(r_lin[0] - k_lin[0]),
                f64::from(g_lin[0] - k_lin[0]),
                f64::from(b_lin[0] - k_lin[0]),
            ],
            [
                f64::from(r_lin[1] - k_lin[1]),
                f64::from(g_lin[1] - k_lin[1]),
                f64::from(b_lin[1] - k_lin[1]),
            ],
            [
                f64::from(r_lin[2] - k_lin[2]),
                f64::from(g_lin[2] - k_lin[2]),
                f64::from(b_lin[2] - k_lin[2]),
            ],
        ];
        let mat_inv = invert_3x3(m);
        let mut cal = Self {
            inv_gamma,
            k_lin,
            mat_inv,
            cal4: gray4,
        };
        for i in 0..4 {
            cal.cal4[i] = cal.correct_rgb(gray4[i]);
        }
        cal
    }

    #[inline]
    pub fn correct_rgb(&self, rgb: [f32; 3]) -> [f32; 3] {
        let de_gamma = undo_gamma(rgb, self.inv_gamma);
        let Some(inv) = self.mat_inv else {
            return de_gamma;
        };
        let lin = srgb_to_linear(de_gamma);
        let v = [
            lin[0] - self.k_lin[0],
            lin[1] - self.k_lin[1],
            lin[2] - self.k_lin[2],
        ];
        let corr_lin = [
            inv[0][0] * v[0] + inv[0][1] * v[1] + inv[0][2] * v[2],
            inv[1][0] * v[0] + inv[1][1] * v[1] + inv[1][2] * v[2],
            inv[2][0] * v[0] + inv[2][1] * v[1] + inv[2][2] * v[2],
        ];
        linear_to_srgb(corr_lin)
    }

    #[inline]
    pub fn quantize_4(&self, rgb: [f32; 3]) -> [u8; 3] {
        let c = self.correct_rgb(rgb);
        [
            nearest_level(c[0], &[self.cal4[0][0], self.cal4[1][0], self.cal4[2][0], self.cal4[3][0]]),
            nearest_level(c[1], &[self.cal4[0][1], self.cal4[1][1], self.cal4[2][1], self.cal4[3][1]]),
            nearest_level(c[2], &[self.cal4[0][2], self.cal4[1][2], self.cal4[2][2], self.cal4[3][2]]),
        ]
    }

    #[inline]
    pub fn quantize_8(&self, rgb: [f32; 3], cal8: &[[f32; 3]; 8]) -> [u8; 3] {
        let c = self.correct_rgb(rgb);
        let mut r_ref = [0f32; 8];
        let mut g_ref = [0f32; 8];
        let mut b_ref = [0f32; 8];
        for i in 0..8 {
            r_ref[i] = cal8[i][0];
            g_ref[i] = cal8[i][1];
            b_ref[i] = cal8[i][2];
        }
        [
            nearest_level(c[0], &r_ref),
            nearest_level(c[1], &g_ref),
            nearest_level(c[2], &b_ref),
        ]
    }
}

#[inline]
fn nearest_level(val: f32, refs: &[f32]) -> u8 {
    let mut best_idx = 0usize;
    let mut best_diff = f32::MAX;
    for (i, &r) in refs.iter().enumerate() {
        let d = (val - r).abs();
        if d < best_diff {
            best_diff = d;
            best_idx = i;
        }
    }
    best_idx as u8
}

/// Locked physical coordinates of the fixed Control Beacon on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockedBeacon {
    pub x: u32,
    pub y: u32,
    pub cell_px: u32,
}

impl LockedBeacon {
    pub fn width(&self) -> u32 {
        (BEACON_COLS as u32) * self.cell_px
    }

    pub fn height(&self) -> u32 {
        (BEACON_ROWS as u32) * self.cell_px
    }
}

fn color_close(obs: [f32; 3], target: [u8; 3], tol: f32) -> bool {
    (obs[0] - f32::from(target[0])).abs() <= tol
        && (obs[1] - f32::from(target[1])).abs() <= tol
        && (obs[2] - f32::from(target[2])).abs() <= tol
}

/// Sample the interior center of a cell `(col, row)` inside an `RgbImage` starting at `(ox, oy)`.
pub fn sample_cell_rgb(
    img: &RgbImage,
    ox: i32,
    oy: i32,
    col: usize,
    row: usize,
    cell_px: u32,
) -> Option<[f32; 3]> {
    let x0 = ox + (col as i32) * (cell_px as i32);
    let y0 = oy + (row as i32) * (cell_px as i32);
    if x0 < 0 || y0 < 0 {
        return None;
    }
    let ux0 = x0 as u32;
    let uy0 = y0 as u32;
    if ux0 + cell_px > img.width || uy0 + cell_px > img.height {
        return None;
    }
    if cell_px >= 4 {
        let margin = cell_px / 4;
        let mut sr = 0u32;
        let mut sg = 0u32;
        let mut sb = 0u32;
        let mut cnt = 0u32;
        for dy in margin..(cell_px - margin) {
            for dx in margin..(cell_px - margin) {
                let p = img.pixel(ux0 + dx, uy0 + dy);
                sr += u32::from(p[0]);
                sg += u32::from(p[1]);
                sb += u32::from(p[2]);
                cnt += 1;
            }
        }
        let inv = 1.0 / (cnt as f32);
        Some([sr as f32 * inv, sg as f32 * inv, sb as f32 * inv])
    } else {
        let mid = cell_px / 2;
        let p = img.pixel(ux0 + mid, uy0 + mid);
        Some([f32::from(p[0]), f32::from(p[1]), f32::from(p[2])])
    }
}

/// Unpack 6-bit (4-level) or 9-bit (8-level) symbols into raw bytes.
pub fn symbols_to_bytes(triples: &[[u8; 3]], levels: QuantLevels) -> Vec<u8> {
    match levels {
        QuantLevels::Four => {
            let mut out = Vec::with_capacity((triples.len() * 6) / 8);
            let mut bit_buf: u32 = 0;
            let mut bit_cnt: u32 = 0;
            for &[r, g, b] in triples {
                let sym = (u32::from(r & 3) << 4) | (u32::from(g & 3) << 2) | u32::from(b & 3);
                bit_buf = (bit_buf << 6) | sym;
                bit_cnt += 6;
                while bit_cnt >= 8 {
                    bit_cnt -= 8;
                    out.push(((bit_buf >> bit_cnt) & 0xFF) as u8);
                }
            }
            out
        }
        QuantLevels::Eight => {
            let mut out = Vec::with_capacity((triples.len() * 9) / 8);
            let mut bit_buf: u32 = 0;
            let mut bit_cnt: u32 = 0;
            for &[r, g, b] in triples {
                let sym = (u32::from(r & 7) << 6) | (u32::from(g & 7) << 3) | u32::from(b & 7);
                bit_buf = (bit_buf << 9) | sym;
                bit_cnt += 9;
                while bit_cnt >= 8 {
                    bit_cnt -= 8;
                    out.push(((bit_buf >> bit_cnt) & 0xFF) as u8);
                }
            }
            out
        }
    }
}

/// Pack raw bytes into quantized level triples matching `Protocol.lua:BytesToLevelTriples`.
pub fn bytes_to_symbols(raw: &[u8], total_cells: usize, levels: QuantLevels) -> Vec<[u8; 3]> {
    let mut out = Vec::with_capacity(total_cells);
    match levels {
        QuantLevels::Four => {
            let mut cell_pos = 0usize;
            let mut byte_pos = 0usize;
            while cell_pos < total_cells {
                let b0 = raw.get(byte_pos).copied().unwrap_or(0);
                let b1 = raw.get(byte_pos + 1).copied().unwrap_or(0);
                let b2 = raw.get(byte_pos + 2).copied().unwrap_or(0);
                byte_pos += 3;
                let vals = [
                    b0 >> 2,
                    ((b0 & 0x03) << 4) | (b1 >> 4),
                    ((b1 & 0x0F) << 2) | (b2 >> 6),
                    b2 & 0x3F,
                ];
                for v in vals {
                    if cell_pos < total_cells {
                        out.push([(v >> 4) & 3, (v >> 2) & 3, v & 3]);
                        cell_pos += 1;
                    }
                }
            }
        }
        QuantLevels::Eight => {
            let mut bit_buf: u32 = 0;
            let mut bit_cnt: u32 = 0;
            let mut byte_pos = 0usize;
            for _ in 0..total_cells {
                while bit_cnt < 9 {
                    let b = raw.get(byte_pos).copied().unwrap_or(0);
                    byte_pos += 1;
                    bit_buf = (bit_buf << 8) | u32::from(b);
                    bit_cnt += 8;
                }
                bit_cnt -= 9;
                let v = (bit_buf >> bit_cnt) & 0x1FF;
                bit_buf = if bit_cnt > 0 {
                    bit_buf & ((1 << bit_cnt) - 1)
                } else {
                    0
                };
                out.push([((v >> 6) & 7) as u8, ((v >> 3) & 7) as u8, (v & 7) as u8]);
            }
        }
    }
    out
}

/// Decode a Control Beacon at a known `(x, y, cell_px)` inside `img`.
pub fn decode_beacon_at(
    img: &RgbImage,
    lock: LockedBeacon,
    tol: f32,
) -> Option<(ControlBeacon, ColorCalibration)> {
    let ox = lock.x as i32;
    let oy = lock.y as i32;
    let cp = lock.cell_px;
    let c_max = BEACON_COLS - 1;
    let r_max = BEACON_ROWS - 1;

    let tl0 = sample_cell_rgb(img, ox, oy, 0, 0, cp)?;
    let tl1 = sample_cell_rgb(img, ox, oy, 1, 0, cp)?;
    let tr0 = sample_cell_rgb(img, ox, oy, c_max - 1, 0, cp)?;
    let tr1 = sample_cell_rgb(img, ox, oy, c_max, 0, cp)?;
    let bl0 = sample_cell_rgb(img, ox, oy, 0, r_max, cp)?;
    let bl1 = sample_cell_rgb(img, ox, oy, 1, r_max, cp)?;
    let br0 = sample_cell_rgb(img, ox, oy, c_max - 1, r_max, cp)?;
    let br1 = sample_cell_rgb(img, ox, oy, c_max, r_max, cp)?;

    let gray4 = [
        sample_cell_rgb(img, ox, oy, 2, 0, cp)?,
        sample_cell_rgb(img, ox, oy, 3, 0, cp)?,
        sample_cell_rgb(img, ox, oy, 4, 0, cp)?,
        sample_cell_rgb(img, ox, oy, 5, 0, cp)?,
    ];
    let red = sample_cell_rgb(img, ox, oy, 2, r_max, cp)?;
    let green = sample_cell_rgb(img, ox, oy, 3, r_max, cp)?;
    let blue = sample_cell_rgb(img, ox, oy, 4, r_max, cp)?;
    let cal = ColorCalibration::from_patches(gray4[0], gray4, red, green, blue);

    // Verify all 8 corner anchors in color-calibrated space (immune to Display P3 / Night Shift!)
    if !(color_close(cal.correct_rgb(tl0), ANCHOR_TL[0], tol)
        && color_close(cal.correct_rgb(tl1), ANCHOR_TL[1], tol)
        && color_close(cal.correct_rgb(tr0), ANCHOR_TR[0], tol)
        && color_close(cal.correct_rgb(tr1), ANCHOR_TR[1], tol)
        && color_close(cal.correct_rgb(bl0), ANCHOR_BL[0], tol)
        && color_close(cal.correct_rgb(bl1), ANCHOR_BL[1], tol)
        && color_close(cal.correct_rgb(br0), ANCHOR_BR[0], tol)
        && color_close(cal.correct_rgb(br1), ANCHOR_BR[1], tol))
    {
        return None;
    }

    let coords = beacon_data_coords();
    let mut triples = Vec::with_capacity(65);
    for &(col, row) in &coords {
        let rgb = sample_cell_rgb(img, ox, oy, col, row, cp)?;
        triples.push(cal.quantize_4(rgb));
    }
    let raw = symbols_to_bytes(&triples, QuantLevels::Four);
    if raw.len() < BEACON_PAYLOAD_BYTES {
        return None;
    }
    let beacon = decode_control_beacon(&raw[..BEACON_PAYLOAD_BYTES]).ok()?;
    Some((beacon, cal))
}

/// Scan a full desktop/window RGB image to locate the fixed `20x4` Control Beacon.
pub fn locate_beacon(
    img: &RgbImage,
    tol: f32,
) -> Option<(LockedBeacon, ControlBeacon, ColorCalibration)> {
    let w = img.width;
    let h = img.height;
    let is_magenta = |x: u32, y: u32| -> bool {
        let p = img.pixel(x, y);
        let r = i16::from(p[0]);
        let g = i16::from(p[1]);
        let b = i16::from(p[2]);
        r >= 140 && b >= 140 && (r - g) >= 60 && (b - g) >= 60
    };

    for y in 0..h {
        let mut x = 0u32;
        while x < w {
            if is_magenta(x, y)
                && (x == 0 || !is_magenta(x - 1, y))
                && (y == 0 || !is_magenta(x, y - 1))
            {
                let mut run_w = 0u32;
                let max_c = 16.min(w - x);
                while run_w < max_c && is_magenta(x + run_w, y) {
                    run_w += 1;
                }
                if run_w >= 2 {
                    let mut run_h = 0u32;
                    let max_r = 16.min(h - y);
                    while run_h < max_r && is_magenta(x, y + run_h) {
                        run_h += 1;
                    }
                    if run_w.abs_diff(run_h) <= 1 {
                        let lock = LockedBeacon {
                            x,
                            y,
                            cell_px: run_w,
                        };
                        if let Some((beacon, cal)) = decode_beacon_at(img, lock, tol) {
                            return Some((lock, beacon, cal));
                        }
                    }
                }
                x += run_w.max(1);
            } else {
                x += 1;
            }
        }
    }
    None
}

/// Sample and demodulate raw bytes from a dynamic FAST or DATA optical lane.
pub fn decode_lane_bytes(
    img: &RgbImage,
    beacon_origin_x: i32,
    beacon_origin_y: i32,
    lane: &LaneDescriptor,
    cal: &ColorCalibration,
) -> WbResult<Vec<u8>> {
    let ox = beacon_origin_x + i32::from(lane.offset_x_px);
    let oy = beacon_origin_y + i32::from(lane.offset_y_px);
    let cols = usize::from(lane.cols);
    let rows = usize::from(lane.rows);
    let cp = u32::from(lane.cell_px);
    let skip = if lane.local_cal8 { 8usize } else { 0usize };
    let total_cells = cols * rows;
    if total_cells <= skip {
        return Err(WbError::Protocol("Lane grid too small for calibration".into()));
    }

    let cal8 = if lane.levels == QuantLevels::Eight {
        let mut ramp = [[0f32; 3]; 8];
        if lane.local_cal8 {
            for (i, slot) in ramp.iter_mut().enumerate() {
                let raw = sample_cell_rgb(img, ox, oy, i, 0, cp)
                    .ok_or_else(|| WbError::CaptureOutOfBounds("lane local_cal8 out of bounds".into()))?;
                *slot = cal.correct_rgb(raw);
            }
        } else {
            for (i, slot) in ramp.iter_mut().enumerate() {
                let v = f32::from(LEVELS_8[i]);
                *slot = [v, v, v];
            }
        }
        Some(ramp)
    } else {
        None
    };

    let mut triples = Vec::with_capacity(total_cells - skip);
    for idx in skip..total_cells {
        let row = idx / cols;
        let col = idx % cols;
        let rgb = sample_cell_rgb(img, ox, oy, col, row, cp)
            .ok_or_else(|| WbError::CaptureOutOfBounds("lane cell out of bounds".into()))?;
        let q = match lane.levels {
            QuantLevels::Four => cal.quantize_4(rgb),
            QuantLevels::Eight => cal.quantize_8(rgb, cal8.as_ref().unwrap()),
        };
        triples.push(q);
    }

    Ok(symbols_to_bytes(&triples, lane.levels))
}

/// Reference renderer for the fixed `20x4` Control Beacon (used in tests & golden vectors).
pub fn render_beacon_image(beacon: &ControlBeacon, cell_px: u32) -> RgbImage {
    let raw48 = encode_control_beacon(beacon);
    let mut img = RgbImage::new_filled((BEACON_COLS as u32) * cell_px, (BEACON_ROWS as u32) * cell_px, [0, 0, 0]);
    let paint = |img: &mut RgbImage, col: usize, row: usize, rgb: [u8; 3]| {
        for dy in 0..cell_px {
            for dx in 0..cell_px {
                img.set_pixel((col as u32) * cell_px + dx, (row as u32) * cell_px + dy, rgb);
            }
        }
    };
    paint(&mut img, 0, 0, ANCHOR_TL[0]);
    paint(&mut img, 1, 0, ANCHOR_TL[1]);
    paint(&mut img, BEACON_COLS - 2, 0, ANCHOR_TR[0]);
    paint(&mut img, BEACON_COLS - 1, 0, ANCHOR_TR[1]);
    paint(&mut img, 0, BEACON_ROWS - 1, ANCHOR_BL[0]);
    paint(&mut img, 1, BEACON_ROWS - 1, ANCHOR_BL[1]);
    paint(&mut img, BEACON_COLS - 2, BEACON_ROWS - 1, ANCHOR_BR[0]);
    paint(&mut img, BEACON_COLS - 1, BEACON_ROWS - 1, ANCHOR_BR[1]);
    for (i, &lv) in LEVELS_4.iter().enumerate() {
        paint(&mut img, 2 + i, 0, [lv, lv, lv]);
    }
    paint(&mut img, 2, BEACON_ROWS - 1, [255, 0, 0]);
    paint(&mut img, 3, BEACON_ROWS - 1, [0, 255, 0]);
    paint(&mut img, 4, BEACON_ROWS - 1, [0, 0, 255]);

    let coords = beacon_data_coords();
    let triples = bytes_to_symbols(&raw48, coords.len(), QuantLevels::Four);
    for (&(c, r), &[ri, gi, bi]) in coords.iter().zip(triples.iter()) {
        paint(&mut img, c, r, [LEVELS_4[ri as usize], LEVELS_4[gi as usize], LEVELS_4[bi as usize]]);
    }
    img
}

/// Reference renderer for a dynamic optical lane (used in tests & golden vectors).
pub fn render_lane_image(lane: &LaneDescriptor, raw_bytes: &[u8]) -> RgbImage {
    let cp = u32::from(lane.cell_px);
    let cols = usize::from(lane.cols);
    let rows = usize::from(lane.rows);
    let mut img = RgbImage::new_filled((cols as u32) * cp, (rows as u32) * cp, [0, 0, 0]);
    let paint = |img: &mut RgbImage, col: usize, row: usize, rgb: [u8; 3]| {
        for dy in 0..cp {
            for dx in 0..cp {
                img.set_pixel((col as u32) * cp + dx, (row as u32) * cp + dy, rgb);
            }
        }
    };
    let skip = if lane.local_cal8 {
        for (i, &lv) in LEVELS_8.iter().enumerate() {
            paint(&mut img, i, 0, [lv, lv, lv]);
        }
        8usize
    } else {
        0usize
    };
    let total_data = cols * rows - skip;
    let triples = bytes_to_symbols(raw_bytes, total_data, lane.levels);
    for (i, &[ri, gi, bi]) in triples.iter().enumerate() {
        let cell_idx = skip + i;
        let row = cell_idx / cols;
        let col = cell_idx % cols;
        let rgb = match lane.levels {
            QuantLevels::Four => [LEVELS_4[ri as usize], LEVELS_4[gi as usize], LEVELS_4[bi as usize]],
            QuantLevels::Eight => [LEVELS_8[ri as usize], LEVELS_8[gi as usize], LEVELS_8[bi as usize]],
        };
        paint(&mut img, col, row, rgb);
    }
    img
}
