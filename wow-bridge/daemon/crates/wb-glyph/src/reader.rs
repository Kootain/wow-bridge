//! Business-agnostic Glyph Canvas reader, per-module dirty-rect pixel cache, and diff engine.
//!
//! Decodes `WB<ver2><m><adv2><gap> 0123456789.:smhd` calibration headers and generic
//! `|<mod_id>|<f0>§<f1>§...§` rows with zero game-domain knowledge.

use std::collections::{BTreeMap, HashMap};

use wb_types::capture::RgbImage;
use wb_types::ipc::{GlyphModuleState, ServerMsg};
use wb_types::proto::ManifestGlyphBox;

use crate::codec::{GlyphCodec, CODEC_VERSION, GLYPH_H, GLYPH_W};

pub const CAL_PREFIX: &str = "WB";
pub const CAL_TAIL: &str = " 0123456789.:smhd";
pub const CAL_LEN: usize = 2 + 2 + 1 + 2 + 1 + 17; // 25 chars
pub const MOD_DELIM: char = '|';
pub const FIELD_SEP: char = '§';

const SEARCH_RADIUS: i32 = 4;
const THRESHOLD: u8 = 80;
const FIELD_DY: [i32; 4] = [0, 1, -1, 2];
const START_DX: [i32; 4] = [1, 0, 2, -1];
const EMPTY_DX: [i32; 3] = [2, 1, 3];
const MAX_MOD_ID_LEN: usize = 24;
const MAX_FIELDS_FALLBACK: usize = 8;

/// Verified runtime geometry extracted from the calibration row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalOrigin {
    pub x: u32,
    pub y: u32,
    pub m: u32,
    pub adv: u32,
    pub gap_y: u32,
}

impl CalOrigin {
    #[inline]
    pub fn row_h(self) -> u32 {
        (GLYPH_H + self.gap_y) * self.m
    }
}

/// Output emitted by [`GlyphDecoder::decode_frame`] only when `available` or ≥1 module changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlyphDiffOutput {
    pub base_rev: u64,
    pub rev: u64,
    pub available: bool,
    pub updated: BTreeMap<String, GlyphModuleState>,
    pub removed: Vec<String>,
}

/// Stateful high-speed Glyph Canvas decoder with:
/// 1. Cached calibration origin (`~3 µs` verification on steady frames)
/// 2. Per-module 64-bit FNV-1a dirty-rect pixel hash cache (`0.00 ms` skip for unchanged modules)
/// 3. Module-level delta emission (`0 bytes` IPC when nothing changed)
#[derive(Debug, Default)]
pub struct GlyphDecoder {
    origin_hint: Option<CalOrigin>,
    box_cache: HashMap<String, (u64, BTreeMap<String, GlyphModuleState>)>,
    rev: u64,
    available: bool,
    modules: BTreeMap<String, GlyphModuleState>,
    cache_hits: u64,
    cache_misses: u64,
}

impl GlyphDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    pub fn is_available(&self) -> bool {
        self.available
    }

    pub fn modules(&self) -> &BTreeMap<String, GlyphModuleState> {
        &self.modules
    }

    pub fn cache_stats(&self) -> (u64, u64) {
        (self.cache_hits, self.cache_misses)
    }

    pub fn reset(&mut self) {
        self.origin_hint = None;
        self.box_cache.clear();
        self.available = false;
        self.modules.clear();
    }

    /// Build a full `ServerMsg::GlyphSnapshot` representing the latest decoded state.
    pub fn snapshot(&self, captured_at_ns: u64) -> ServerMsg {
        ServerMsg::GlyphSnapshot {
            rev: self.rev,
            captured_at_ns,
            available: self.available,
            modules: self.modules.clone(),
        }
    }

    /// Mark canvas unavailable (e.g., when `AUX_ROI` is disabled or beacon lost).
    /// Returns `Some(GlyphDiffOutput)` only if `available` transitioned `true -> false`.
    pub fn mark_unavailable(&mut self) -> Option<GlyphDiffOutput> {
        self.origin_hint = None;
        self.box_cache.clear();
        if !self.available && self.modules.is_empty() {
            return None;
        }
        let base_rev = self.rev;
        self.rev += 1;
        let removed: Vec<String> = self.modules.keys().cloned().collect();
        self.available = false;
        self.modules.clear();
        Some(GlyphDiffOutput {
            base_rev,
            rev: self.rev,
            available: false,
            updated: BTreeMap::new(),
            removed,
        })
    }

    /// Decode one `AUX_ROI` RGB frame and return a module-level delta ONLY if anything changed.
    pub fn decode_frame(
        &mut self,
        img: &RgbImage,
        boxes: &[ManifestGlyphBox],
    ) -> Option<GlyphDiffOutput> {
        let codec = GlyphCodec::global();
        let Some(origin) = locate_calibration(img, codec, self.origin_hint) else {
            return self.mark_unavailable();
        };
        if self.origin_hint != Some(origin) {
            self.origin_hint = Some(origin);
            self.box_cache.clear();
        }

        let mut next_modules: BTreeMap<String, GlyphModuleState> = BTreeMap::new();

        if !boxes.is_empty() {
            for gbox in boxes {
                let bx = origin.x.saturating_add(u32::from(gbox.x));
                let by = origin.y.saturating_add(u32::from(gbox.y));
                let bw = u32::from(gbox.w);
                let bh = u32::from(gbox.h);
                if bw == 0 || bh == 0 || bx >= img.width || by >= img.height {
                    for mid in &gbox.mod_ids {
                        next_modules.insert(
                            mid.clone(),
                            GlyphModuleState {
                                complete: false,
                                rows: Vec::new(),
                            },
                        );
                    }
                    continue;
                }
                let eff_w = bw.min(img.width - bx);
                let eff_h = bh.min(img.height - by);
                let hash = hash_rgb_rect(img, bx, by, eff_w, eff_h);

                if let Some((prev_hash, cached)) = self.box_cache.get(&gbox.key) {
                    if *prev_hash == hash {
                        self.cache_hits += 1;
                        for (k, v) in cached {
                            next_modules.insert(k.clone(), v.clone());
                        }
                        continue;
                    }
                }

                self.cache_misses += 1;
                let decoded = decode_box_region(img, codec, origin, bx, by, eff_w, eff_h, gbox);
                for (k, v) in &decoded {
                    next_modules.insert(k.clone(), v.clone());
                }
                self.box_cache.insert(gbox.key.clone(), (hash, decoded));
            }
        } else {
            // Self-describing fallback: scan full ROI below calibration header
            let start_y = origin.y.saturating_add(origin.row_h());
            if start_y < img.height {
                let decoded = decode_fallback_region(
                    img,
                    codec,
                    origin,
                    origin.x,
                    start_y,
                    img.width - origin.x,
                    img.height - start_y,
                );
                next_modules = decoded;
            }
        }

        // Compute module-level diff against previous state
        let mut updated = BTreeMap::new();
        let mut removed = Vec::new();
        for (k, v) in &next_modules {
            if self.modules.get(k) != Some(v) {
                updated.insert(k.clone(), v.clone());
            }
        }
        for k in self.modules.keys() {
            if !next_modules.contains_key(k) {
                removed.push(k.clone());
            }
        }

        if self.available && updated.is_empty() && removed.is_empty() {
            return None;
        }

        let base_rev = self.rev;
        self.rev += 1;
        self.available = true;
        self.modules = next_modules;

        Some(GlyphDiffOutput {
            base_rev,
            rev: self.rev,
            available: true,
            updated,
            removed,
        })
    }
}

/// Fast 64-bit FNV-1a checksum over an RGB sub-rectangle for dirty-rect caching.
#[inline]
fn hash_rgb_rect(img: &RgbImage, x: u32, y: u32, w: u32, h: u32) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let stride = (img.width as usize) * 3;
    let x_off = (x as usize) * 3;
    let row_bytes = (w as usize) * 3;
    for r in 0..(h as usize) {
        let start = ((y as usize) + r) * stride + x_off;
        for &b in &img.data[start..start + row_bytes] {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

#[inline]
fn pixel_is_ink(img: &RgbImage, x: u32, y: u32) -> bool {
    let rgb = img.pixel(x, y);
    rgb[0].max(rgb[1]).max(rgb[2]) >= THRESHOLD
}

#[inline]
fn pixel_is_pure_bw(img: &RgbImage, x: u32, y: u32) -> bool {
    let rgb = img.pixel(x, y);
    let max_c = rgb[0].max(rgb[1]).max(rgb[2]);
    let min_c = rgb[0].min(rgb[1]).min(rgb[2]);
    max_c <= 8 || min_c >= 247
}

fn rect_is_pure_bw(img: &RgbImage, x: u32, y: u32, w: u32, h: u32) -> bool {
    if x + w > img.width || y + h > img.height {
        return false;
    }
    for dy in 0..h {
        for dx in 0..w {
            if !pixel_is_pure_bw(img, x + dx, y + dy) {
                return false;
            }
        }
    }
    true
}

/// Sample a single `4×5` glyph cell at `(x, y)` with scale `m` into a 20-bit codeword.
#[inline]
fn sample_glyph_code(img: &RgbImage, x: i32, y: i32, m: u32) -> Option<u32> {
    if x < 0 || y < 0 {
        return None;
    }
    let ux = x as u32;
    let uy = y as u32;
    if ux + GLYPH_W * m > img.width || uy + GLYPH_H * m > img.height {
        return None;
    }
    let half = m / 2;
    let mut code = 0u32;
    for r in 0..GLYPH_H {
        let py = uy + r * m + half;
        for c in 0..GLYPH_W {
            let px = ux + c * m + half;
            code = (code << 1) | u32::from(pixel_is_ink(img, px, py));
        }
    }
    Some(code)
}

#[inline]
fn read_glyph(
    img: &RgbImage,
    codec: &GlyphCodec,
    x: i32,
    y: i32,
    m: u32,
    exact: bool,
) -> Option<char> {
    let code = sample_glyph_code(img, x, y, m)?;
    let (ch, corrected) = codec.decode_code(code)?;
    if exact && corrected {
        return None;
    }
    Some(ch)
}

fn has_ink_glyph(img: &RgbImage, x: i32, y: i32, m: u32) -> bool {
    sample_glyph_code(img, x, y, m).is_some_and(|c| c != 0)
}

fn looks_like_inked_row(img: &RgbImage, x: u32, y: u32, m: u32, adv: u32) -> bool {
    let mut hits = 0u32;
    for i in 0..3 {
        if has_ink_glyph(img, (x + i * adv) as i32, y as i32, m) {
            hits += 1;
        }
    }
    hits >= 2
}

fn parse_cal_line(s: &str) -> Option<(u32, u32, u32)> {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() != CAL_LEN {
        return None;
    }
    if chars[0] != 'W' || chars[1] != 'B' {
        return None;
    }
    let ver_str: String = chars[2..4].iter().collect();
    let ver = u8::from_str_radix(&ver_str, 16).ok()?;
    if ver != CODEC_VERSION {
        return None;
    }
    let m = chars[4].to_digit(10)?;
    if !(1..=3).contains(&m) {
        return None;
    }
    let adv_str: String = chars[5..7].iter().collect();
    let adv = adv_str.parse::<u32>().ok()?;
    let gap_y = chars[7].to_digit(10)?;
    if !(1..=4).contains(&gap_y) {
        return None;
    }
    let tail: String = chars[8..].iter().collect();
    if tail != CAL_TAIL {
        return None;
    }
    Some((m, adv, gap_y))
}

fn check_cal_at(img: &RgbImage, codec: &GlyphCodec, x: u32, y: u32, adv: u32, m: u32) -> Option<CalOrigin> {
    if read_glyph(img, codec, x as i32, y as i32, m, false) != Some('W') {
        return None;
    }
    let mut s = String::with_capacity(CAL_LEN);
    for i in 0..CAL_LEN {
        let gx = (x + (i as u32) * adv) as i32;
        let ch = read_glyph(img, codec, gx, y as i32, m, true)?;
        s.push(ch);
    }
    let (parsed_m, parsed_adv, gap_y) = parse_cal_line(&s)?;
    if parsed_m != m || parsed_adv != adv {
        return None;
    }
    Some(CalOrigin {
        x,
        y,
        m,
        adv,
        gap_y,
    })
}

pub fn locate_calibration(
    img: &RgbImage,
    codec: &GlyphCodec,
    hint: Option<CalOrigin>,
) -> Option<CalOrigin> {
    if let Some(h) = hint {
        if check_cal_at(img, codec, h.x, h.y, h.adv, h.m) == Some(h) {
            return Some(h);
        }
    }
    for m in 1..=3u32 {
        for adv in (GLYPH_W * m)..=(GLYPH_W * m + 4) {
            for dy in 0..=(SEARCH_RADIUS as u32 * 2) {
                if dy >= img.height {
                    break;
                }
                for dx in 0..=(SEARCH_RADIUS as u32 * 2) {
                    if dx >= img.width {
                        break;
                    }
                    if let Some(o) = check_cal_at(img, codec, dx, dy, adv, m) {
                        return Some(o);
                    }
                }
            }
        }
    }
    None
}

/// Try reading an exact `|<mod_id>|` prefix starting at `(x, y)`.
/// Returns `(mod_id, right_edge_x_after_closing_pipe)` on success.
fn try_read_mod_prefix(
    img: &RgbImage,
    codec: &GlyphCodec,
    x: u32,
    y: u32,
    origin: CalOrigin,
    limit_x: u32,
) -> Option<(String, u32)> {
    let m = origin.m;
    let adv = origin.adv;
    if read_glyph(img, codec, x as i32, y as i32, m, true) != Some(MOD_DELIM) {
        return None;
    }
    let mut mod_id = String::new();
    let mut gx = x + adv;
    for _ in 0..MAX_MOD_ID_LEN {
        if gx + GLYPH_W * m > limit_x {
            return None;
        }
        let ch = read_glyph(img, codec, gx as i32, y as i32, m, true)?;
        if ch == MOD_DELIM {
            if mod_id.is_empty() {
                return None;
            }
            return Some((mod_id, gx + GLYPH_W * m));
        }
        mod_id.push(ch);
        gx += adv;
    }
    None
}

fn find_sep(img: &RgbImage, codec: &GlyphCodec, x: i32, y: i32, m: u32, offsets: &[i32]) -> Option<i32> {
    for &d in offsets {
        if read_glyph(img, codec, x + d, y, m, true) == Some(FIELD_SEP) {
            return Some(x + d);
        }
    }
    None
}

fn scan_sep(img: &RgbImage, codec: &GlyphCodec, x: i32, y: i32, m: u32, limit_x: i32) -> Option<i32> {
    let mut xx = x;
    while xx + (GLYPH_W * m) as i32 <= limit_x {
        if read_glyph(img, codec, xx, y, m, true) == Some(FIELD_SEP) {
            return Some(xx);
        }
        xx += 1;
    }
    None
}

enum GapResync {
    NextGlyph(i32, char),
    EndOfField(i32),
    Lost,
}

/// Recover alignment after a missing-charset blank gap (`code == 0`), inline icon texture,
/// or fallback-font glyph (`decode_code == None`) inside a field, scanning forward for either
/// the closing `§` or a verified exact-CRC WkGlyph character (confirmed by an exact follower
/// glyph or `§`).
fn resync_after_gap(
    img: &RgbImage,
    codec: &GlyphCodec,
    start_x: i32,
    fy: i32,
    row_y: i32,
    m: u32,
    adv: i32,
    limit_x: i32,
) -> GapResync {
    let gw = (GLYPH_W * m) as i32;
    let mut nx = start_x;
    while nx + gw <= limit_x {
        if read_glyph(img, codec, nx, row_y, m, true) == Some(FIELD_SEP)
            || read_glyph(img, codec, nx, fy, m, true) == Some(FIELD_SEP)
        {
            return GapResync::EndOfField(nx + gw);
        }
        if let Some(ch) = read_glyph(img, codec, nx, fy, m, true) {
            if ch != FIELD_SEP && ch != '\u{FFFD}' {
                let confirmed_by_sep =
                    find_sep(img, codec, nx + gw, row_y, m, &[0, 1, 2, -1]).is_some()
                        || find_sep(img, codec, nx + gw, fy, m, &[0, 1, 2, -1]).is_some()
                        || read_glyph(img, codec, nx + adv, row_y, m, true) == Some(FIELD_SEP)
                        || read_glyph(img, codec, nx + adv, fy, m, true) == Some(FIELD_SEP);
                let confirmed_by_next = !confirmed_by_sep
                    && nx + adv + gw <= limit_x
                    && matches!(
                        read_glyph(img, codec, nx + adv, fy, m, true),
                        Some(next_ch) if next_ch != FIELD_SEP && next_ch != '\u{FFFD}'
                    );
                if confirmed_by_sep || confirmed_by_next {
                    return GapResync::NextGlyph(nx, ch);
                }
            }
        }
        nx += 1;
    }
    GapResync::Lost
}

/// Read `num_fields` fields terminated by `§` starting immediately after `|<mod_id>|`.
/// If `num_fields == 0`, reads until no more `§`-terminated fields exist on this row (up to `MAX_FIELDS_FALLBACK`).
fn read_row_fields(
    img: &RgbImage,
    codec: &GlyphCodec,
    start_x: u32,
    y: u32,
    origin: CalOrigin,
    num_fields: usize,
    limit_x: u32,
) -> Option<Vec<Option<String>>> {
    let m = origin.m;
    let adv = origin.adv as i32;
    let gw = (GLYPH_W * m) as i32;
    let lim = limit_x as i32;
    let target_count = if num_fields == 0 {
        MAX_FIELDS_FALLBACK
    } else {
        num_fields
    };

    let mut fields: Vec<Option<String>> = Vec::with_capacity(target_count);
    let mut cur_x = start_x as i32;

    for f_idx in 0..target_count {
        // 1. Check for empty field: `§` immediately right of previous delimiter
        if let Some(sep_x) = find_sep(img, codec, cur_x, y as i32, m, &EMPTY_DX) {
            fields.push(Some(String::new()));
            cur_x = sep_x + gw;
            continue;
        }

        // 2. Locate first character of field (exact CRC + follower/`§` confirmation across
        // small (dx, dy) jitter window so dense inline textures like raid target icons cannot
        // falsely match a single glyph's 4-bit CRC).
        let mut found_start: Option<(i32, i32, char, bool)> = None;
        'search: for &dy in &FIELD_DY {
            let fy = y as i32 + dy;
            for &dx in &START_DX {
                let fx = cur_x + dx;
                if let Some(ch) = read_glyph(img, codec, fx, fy, m, true) {
                    if ch != FIELD_SEP && ch != '\u{FFFD}' {
                        let confirmed_by_sep =
                            find_sep(img, codec, fx + gw, y as i32, m, &[0, 1, 2, -1]).is_some()
                                || find_sep(img, codec, fx + gw, fy, m, &[0, 1, 2, -1]).is_some()
                                || read_glyph(img, codec, fx + adv, y as i32, m, true)
                                    == Some(FIELD_SEP)
                                || read_glyph(img, codec, fx + adv, fy, m, true) == Some(FIELD_SEP);
                        let confirmed_by_next = !confirmed_by_sep
                            && fx + adv + gw <= lim
                            && matches!(
                                read_glyph(img, codec, fx + adv, fy, m, true),
                                Some(next_ch) if next_ch != FIELD_SEP && next_ch != '\u{FFFD}'
                            );
                        let confirmed_ascii_before_gap = !confirmed_by_sep
                            && !confirmed_by_next
                            && ch.is_ascii()
                            && sample_glyph_code(img, fx + adv, fy, m) == Some(0);
                        if confirmed_by_sep || confirmed_by_next || confirmed_ascii_before_gap {
                            found_start = Some((fx, fy, ch, false));
                            break 'search;
                        }
                    }
                }
            }
        }

        // 2b. If the field begins with an inline texture (e.g. raid target icon) or an
        // out-of-charset glyph, scan forward to resync onto the first confirmed WkGlyph run.
        if found_start.is_none() {
            for &dy in &FIELD_DY {
                let fy = y as i32 + dy;
                if let GapResync::NextGlyph(nx, ch) =
                    resync_after_gap(img, codec, cur_x, fy, y as i32, m, adv, lim)
                {
                    found_start = Some((nx, fy, ch, true));
                    break;
                }
            }
        }

        let Some((fx0, fy, first_ch, leading_gap)) = found_start else {
            if num_fields == 0 && f_idx > 0 {
                // In self-describing fallback mode, stop cleanly after the last field
                break;
            }
            // Field unreadable -> try scanning forward for next `§` to recover subsequent fields
            if let Some(sep_x) = scan_sep(img, codec, cur_x, y as i32, m, lim) {
                fields.push(None);
                cur_x = sep_x + gw;
                continue;
            }
            return None;
        };

        let mut text = String::new();
        if leading_gap {
            text.push('?');
        }
        text.push(first_ch);
        let mut gx = fx0 + adv;
        let mut field_ok = true;
        let mut next_cur_x: Option<i32> = None;

        while gx + gw <= lim {
            // Check if trailing `§` sits at `0..=2 px` after the last glyph (at either row y or field fy)
            if let Some(sep_x) = find_sep(img, codec, gx - adv + gw, y as i32, m, &[0, 1, 2, -1])
                .or_else(|| find_sep(img, codec, gx - adv + gw, fy, m, &[0, 1, 2, -1]))
            {
                next_cur_x = Some(sep_x + gw);
                break;
            }
            // Check exact `§` at regular advance
            if read_glyph(img, codec, gx, y as i32, m, true) == Some(FIELD_SEP)
                || read_glyph(img, codec, gx, fy, m, true) == Some(FIELD_SEP)
            {
                next_cur_x = Some(gx + gw);
                break;
            }

            // Read interior character (1-bit error correction allowed because alignment is locked!)
            let Some(code) = sample_glyph_code(img, gx, fy, m) else {
                field_ok = false;
                break;
            };
            if code == 0 {
                // Reached black space -> look ahead for `§` first (normal end of field)
                if let Some(sep_x) = find_sep(img, codec, gx, y as i32, m, &[0, 1, 2, 3])
                    .or_else(|| find_sep(img, codec, gx, fy, m, &[0, 1, 2, 3]))
                {
                    next_cur_x = Some(sep_x + gw);
                    break;
                }
                // Otherwise a character outside WkGlyph's charset (e.g. Traditional/rare CJK)
                // may have rendered a blank gap of arbitrary pixel width before the rest of the field.
                match resync_after_gap(img, codec, gx + 1, fy, y as i32, m, adv, lim) {
                    GapResync::NextGlyph(nx, ch) => {
                        text.push('?');
                        text.push(ch);
                        gx = nx + adv;
                        continue;
                    }
                    GapResync::EndOfField(after_sep) => {
                        text.push('?');
                        next_cur_x = Some(after_sep);
                        break;
                    }
                    GapResync::Lost => {
                        field_ok = false;
                        break;
                    }
                }
            }
            match codec.decode_code(code) {
                Some((ch, _)) => {
                    text.push(ch);
                    gx += adv;
                }
                None => {
                    match resync_after_gap(img, codec, gx + 1, fy, y as i32, m, adv, lim) {
                        GapResync::NextGlyph(nx, ch) => {
                            text.push('?');
                            text.push(ch);
                            gx = nx + adv;
                            continue;
                        }
                        GapResync::EndOfField(after_sep) => {
                            text.push('?');
                            next_cur_x = Some(after_sep);
                            break;
                        }
                        GapResync::Lost => {
                            field_ok = false;
                            if let Some(sep_x) = scan_sep(img, codec, gx, y as i32, m, lim) {
                                next_cur_x = Some(sep_x + gw);
                            }
                            break;
                        }
                    }
                }
            }
        }

        let nx = next_cur_x?;
        fields.push(if field_ok { Some(text) } else { None });
        cur_x = nx;
    }

    if num_fields > 0 && fields.len() != num_fields {
        return None;
    }
    Some(fields)
}

/// Decode a single registered static module bounding box (supports single-mod or multi-group `aura` boxes).
#[allow(clippy::too_many_arguments)]
fn decode_box_region(
    img: &RgbImage,
    codec: &GlyphCodec,
    origin: CalOrigin,
    bx: u32,
    by: u32,
    bw: u32,
    bh: u32,
    gbox: &ManifestGlyphBox,
) -> BTreeMap<String, GlyphModuleState> {
    let mut out: BTreeMap<String, GlyphModuleState> = BTreeMap::new();
    for mid in &gbox.mod_ids {
        out.insert(
            mid.clone(),
            GlyphModuleState {
                complete: true,
                rows: Vec::new(),
            },
        );
    }

    let m = origin.m;
    let adv = origin.adv;
    let row_h = origin.row_h();
    let limit_x = (bx + bw).min(img.width);
    let limit_y = (by + bh).min(img.height);
    let mut y = by;
    let mut last_group_idx: Option<usize> = None;
    let mut unknown_since: Option<usize> = None;

    while y + GLYPH_H * m <= limit_y {
        // Fast O(1) skip of empty/transparent pixel rows
        if !has_ink_glyph(img, bx as i32, y as i32, m) {
            y += 1;
            continue;
        }

        if let Some((mod_id, after_prefix_x)) =
            try_read_mod_prefix(img, codec, bx, y, origin, limit_x)
        {
            let fields = read_row_fields(
                img,
                codec,
                after_prefix_x,
                y,
                origin,
                usize::from(gbox.field_count),
                limit_x,
            );
            let group_idx = gbox.mod_ids.iter().position(|id| id == &mod_id);
            let entry = out.entry(mod_id).or_insert_with(|| GlyphModuleState {
                complete: true,
                rows: Vec::new(),
            });
            match fields {
                Some(row) => {
                    if row.iter().any(Option::is_none) {
                        entry.complete = false;
                    }
                    entry.rows.push(row);
                }
                None => {
                    entry.complete = false;
                }
            }

            if let Some(cur_idx) = group_idx {
                if let Some(since_idx) = unknown_since.take() {
                    let lo = since_idx.min(cur_idx);
                    let hi = cur_idx.min(gbox.mod_ids.len().saturating_sub(1));
                    for mod_id in gbox.mod_ids.iter().take(hi + 1).skip(lo) {
                        if let Some(st) = out.get_mut(mod_id) {
                            st.complete = false;
                        }
                    }
                }
                last_group_idx = Some(last_group_idx.map_or(cur_idx, |p| p.max(cur_idx)));
            }
            y += row_h;
            continue;
        }

        // Ink found at bx, but not a valid `|<mod_id>|` at exact y.
        // Check if a valid prefix begins within `1..row_h` below (row top peeked early).
        let mut ahead_y = None;
        for d in 1..row_h {
            if y + d + GLYPH_H * m > limit_y {
                break;
            }
            if try_read_mod_prefix(img, codec, bx, y + d, origin, limit_x).is_some() {
                ahead_y = Some(y + d);
                break;
            }
        }
        if let Some(ay) = ahead_y {
            y = ay;
            continue;
        }

        // If this looks like a corrupted/occluded panel row (pure B&W inked text, or non-B&W occlusion on an inked row)
        if looks_like_inked_row(img, bx, y, m, adv)
            && rect_is_pure_bw(img, bx, y, (2 * adv).min(bw), GLYPH_H * m)
        {
            if unknown_since.is_none() {
                unknown_since = Some(last_group_idx.unwrap_or(0));
            }
            y += row_h;
        } else {
            y += 1;
        }
    }

    // Any unresolved unknown row at the bottom marks remaining groups incomplete
    if let Some(since_idx) = unknown_since {
        for mod_id in gbox.mod_ids.iter().skip(since_idx) {
            if let Some(st) = out.get_mut(mod_id) {
                st.complete = false;
            }
        }
    }

    // Total rows hitting `max_rows` means the container may have truncated entries -> `complete = false`
    if gbox.max_rows > 0 {
        let total_rows: usize = out.values().map(|st| st.rows.len()).sum();
        if total_rows >= usize::from(gbox.max_rows) {
            for st in out.values_mut() {
                st.complete = false;
            }
        }
    }

    out
}

/// Self-describing fallback scanner when Manifest `glyph_boxes` have not yet arrived.
fn decode_fallback_region(
    img: &RgbImage,
    codec: &GlyphCodec,
    origin: CalOrigin,
    rx: u32,
    ry: u32,
    rw: u32,
    rh: u32,
) -> BTreeMap<String, GlyphModuleState> {
    let mut out: BTreeMap<String, GlyphModuleState> = BTreeMap::new();
    let m = origin.m;
    let row_h = origin.row_h();
    let limit_x = (rx + rw).min(img.width);
    let limit_y = (ry + rh).min(img.height);
    let mut y = ry;

    while y + GLYPH_H * m <= limit_y {
        let mut x = rx;
        let mut found_on_row = false;
        while x + GLYPH_W * m <= limit_x {
            if has_ink_glyph(img, x as i32, y as i32, m) {
                if let Some((mod_id, after_prefix_x)) =
                    try_read_mod_prefix(img, codec, x, y, origin, limit_x)
                {
                    if let Some(fields) =
                        read_row_fields(img, codec, after_prefix_x, y, origin, 0, limit_x)
                    {
                        let entry = out.entry(mod_id).or_insert_with(|| GlyphModuleState {
                            complete: true,
                            rows: Vec::new(),
                        });
                        if fields.iter().any(Option::is_none) {
                            entry.complete = false;
                        }
                        entry.rows.push(fields);
                        found_on_row = true;
                        break;
                    }
                }
            }
            x += origin.adv;
        }
        y += if found_on_row { row_h } else { 1 };
    }

    out
}
