//! WkGlyph `[20, 13]` linear CRC bitmap font codec (100% bit-compatible with `WkGlyph.ttf`).
//!
//! Each glyph is a `4 × 5 = 20`-bit monochrome matrix (`W = 4`, `H = 5`) ordered row-major,
//! MSB first: 13-bit charset index + 7-bit CRC (`POLY = 0x53`), XOR'd with `MASK = 0b11101`.
//! Minimum Hamming distance = 4: corrects any 1-bit flip and detects any 2–3-bit flip.

use std::collections::HashMap;
use std::sync::OnceLock;

use wb_types::capture::RgbImage;

pub const CODEC_VERSION: u8 = 1;
pub const GLYPH_W: u32 = 4;
pub const GLYPH_H: u32 = 5;
pub const BITS: u32 = GLYPH_W * GLYPH_H; // 20
pub const DATA_BITS: u32 = 13;
pub const CHECK_BITS: u32 = BITS - DATA_BITS; // 7
pub const POLY: u32 = 0x53;
pub const MASK: u32 = 0b11101;

const CHARSET_STR: &str = include_str!("wkglyph_charset.txt");
const LUT_INVALID: u16 = 0xFFFF;
const LUT_CORRECTED_FLAG: u16 = 1 << 15;
const LUT_INDEX_MASK: u16 = (1 << DATA_BITS) - 1;

pub struct GlyphCodec {
    chars: Vec<char>,
    index_by_char: HashMap<char, u16>,
    /// 2 MiB lookup table indexed by 20-bit codeword (`0..1<<20`).
    /// `0xFFFF` = invalid; bit 15 = 1-bit corrected; bits 0..12 = charset index.
    lut: Box<[u16]>,
}

static CODEC: OnceLock<GlyphCodec> = OnceLock::new();

#[inline]
pub fn crc7(value: u32) -> u32 {
    let mut r = 0u32;
    let mask = (1u32 << CHECK_BITS) - 1;
    for i in (0..DATA_BITS).rev() {
        let top = (r >> (CHECK_BITS - 1)) & 1;
        r = (r << 1) & mask;
        if (top ^ ((value >> i) & 1)) != 0 {
            r ^= POLY;
        }
    }
    r
}

#[inline]
pub fn encode_index(index: u32) -> u32 {
    debug_assert!(index < (1 << DATA_BITS));
    ((index << CHECK_BITS) | crc7(index)) ^ MASK
}

impl GlyphCodec {
    pub fn global() -> &'static Self {
        CODEC.get_or_init(Self::build)
    }

    fn build() -> Self {
        let chars: Vec<char> = CHARSET_STR.chars().collect();
        let mut index_by_char = HashMap::with_capacity(chars.len());
        for (i, &ch) in chars.iter().enumerate() {
            index_by_char.insert(ch, i as u16);
        }

        let mut lut = vec![LUT_INVALID; 1usize << BITS].into_boxed_slice();
        // Fill 1-bit error neighbors first, then exact codewords (exact wins).
        for i in 0..chars.len() {
            let code = encode_index(i as u32) as usize;
            let corr_val = (i as u16) | LUT_CORRECTED_FLAG;
            for bit in 0..BITS {
                lut[code ^ (1usize << bit)] = corr_val;
            }
        }
        for i in 0..chars.len() {
            let code = encode_index(i as u32) as usize;
            lut[code] = i as u16;
        }

        Self {
            chars,
            index_by_char,
            lut,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.chars.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    #[inline]
    pub fn index_of(&self, ch: char) -> u16 {
        self.index_by_char.get(&ch).copied().unwrap_or(0)
    }

    #[inline]
    pub fn encode_char(&self, ch: char) -> u32 {
        encode_index(u32::from(self.index_of(ch)))
    }

    /// Decode a 20-bit codeword into `(char, was_1bit_corrected)`.
    /// Returns `None` for invalid codewords (or all-black `0`).
    #[inline]
    pub fn decode_code(&self, code: u32) -> Option<(char, bool)> {
        if code == 0 || code >= (1 << BITS) {
            return None;
        }
        let v = self.lut[code as usize];
        if v == LUT_INVALID {
            return None;
        }
        let corrected = (v & LUT_CORRECTED_FLAG) != 0;
        let idx = (v & LUT_INDEX_MASK) as usize;
        self.chars.get(idx).copied().map(|ch| (ch, corrected))
    }

    /// Render a single character at `(ox, oy)` onto an `RgbImage` with pure-black backing
    /// and pure-white glyph ink at cell scale `m` (used in unit tests & synthetic fixtures).
    pub fn render_char(&self, img: &mut RgbImage, ox: u32, oy: u32, ch: char, m: u32) {
        let code = self.encode_char(ch);
        for row in 0..GLYPH_H {
            for col in 0..GLYPH_W {
                let bit_idx = BITS - 1 - (row * GLYPH_W + col);
                let on = ((code >> bit_idx) & 1) != 0;
                let rgb = if on { [255, 255, 255] } else { [0, 0, 0] };
                for dy in 0..m {
                    for dx in 0..m {
                        let px = ox + col * m + dx;
                        let py = oy + row * m + dy;
                        if px < img.width && py < img.height {
                            img.set_pixel(px, py, rgb);
                        }
                    }
                }
            }
        }
    }

    /// Render a text string horizontally with fixed advance `adv` (painting black backing
    /// behind the full string footprint, just like `GlyphPanel.lua`).
    pub fn render_str(&self, img: &mut RgbImage, ox: u32, oy: u32, text: &str, adv: u32, m: u32) -> u32 {
        let mut x = ox;
        let char_h = GLYPH_H * m;
        for ch in text.chars() {
            // Paint full advance slot black first so inter-glyph gap is pure black
            for dy in 0..char_h {
                for dx in 0..adv {
                    if x + dx < img.width && oy + dy < img.height {
                        img.set_pixel(x + dx, oy + dy, [0, 0, 0]);
                    }
                }
            }
            self.render_char(img, x, oy, ch, m);
            x += adv;
        }
        x
    }
}
