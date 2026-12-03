//! `wb-glyph`: Universal business-agnostic Secret-Text Glyph Canvas decoder.
//!
//! Decodes `WkGlyph.ttf` (`[20, 13]` linear CRC 4×5 monochrome bitmaps) directly in Rust
//! (`< 0.3 ms` per frame) with per-module dirty-rect pixel caching and module-level diffing.

pub mod codec;
pub mod reader;

pub use codec::{GlyphCodec, CODEC_VERSION, GLYPH_H, GLYPH_W};
pub use reader::{CalOrigin, GlyphDecoder, GlyphDiffOutput, CAL_PREFIX, CAL_TAIL, FIELD_SEP, MOD_DELIM};

#[cfg(test)]
mod tests {
    use super::*;
    use wb_types::capture::RgbImage;
    use wb_types::proto::ManifestGlyphBox;

    #[allow(clippy::too_many_arguments)]
    fn render_chained_row(
        codec: &GlyphCodec,
        img: &mut RgbImage,
        ox: u32,
        oy: u32,
        mod_id: &str,
        fields: &[&str],
        adv: u32,
        m: u32,
    ) {
        let prefix = format!("|{mod_id}|");
        let mut x = codec.render_str(img, ox, oy, &prefix, adv, m);
        for f in fields {
            if f.is_empty() {
                // 1px gap + `§` for empty field
                x += 1;
                x = codec.render_str(img, x, oy, "§", adv, m);
            } else {
                x += 1;
                x = codec.render_str(img, x, oy, f, adv, m);
                x += 1;
                x = codec.render_str(img, x, oy, "§", adv, m);
            }
        }
    }

    #[test]
    fn codec_exact_vectors_and_1bit_error_correction() {
        let codec = GlyphCodec::global();
        assert_eq!(codec.len(), 7543);
        assert_eq!(codec.encode_char('|'), 0x02ebd);
        assert_eq!(codec.encode_char('§'), 0x030af);
        assert_eq!(codec.encode_char('奥'), 0x3a5a1);
        assert_eq!(codec.encode_char('玛'), 0x8027b);

        // Exact decode
        let code = codec.encode_char('奥');
        assert_eq!(codec.decode_code(code), Some(('奥', false)));

        // Every single 1-bit flip must be corrected cleanly
        for bit in 0..20 {
            let flipped = code ^ (1 << bit);
            assert_eq!(codec.decode_code(flipped), Some(('奥', true)));
        }

        // All-black + any single noise pixel must NOT decode to any character
        assert_eq!(codec.decode_code(0), None);
        for bit in 0..20 {
            assert_eq!(codec.decode_code(1 << bit), None);
        }
    }

    #[test]
    fn multi_module_shelf_decode_dirty_cache_and_diff() {
        let codec = GlyphCodec::global();
        let m = 1u32;
        let adv = 4u32;
        let gap_y = 2u32;
        let row_h = (GLYPH_H + gap_y) * m; // 7px

        // Two static shelf-packed boxes side-by-side below calibration row (y=9):
        // Box 1 ("vitals"): x=0, y=9, w=88, h=28 (4 rows, 2 fields)
        // Box 2 ("player_auras"): x=92, y=9, w=120, h=42 (6 rows, 3 fields, groups ["pb", "pd"])
        let boxes = vec![
            ManifestGlyphBox {
                key: "vitals".into(),
                mod_ids: vec!["vitals".into()],
                x: 0,
                y: 9,
                w: 88,
                h: 28,
                field_count: 2,
                max_rows: 4,
            },
            ManifestGlyphBox {
                key: "player_auras".into(),
                mod_ids: vec!["pb".into(), "pd".into()],
                x: 92,
                y: 9,
                w: 120,
                h: 42,
                field_count: 3,
                max_rows: 6,
            },
        ];

        let mut img = RgbImage::new_filled(224, 64, [30, 40, 50]); // simulated game background
        let cal = format!("WB011042{CAL_TAIL}");
        // Shift calibration origin slightly (+2, +1) to test locator
        codec.render_str(&mut img, 2, 1, &cal, adv, m);

        // Render Box 1 rows
        render_chained_row(codec, &mut img, 2, 1 + 9, "vitals", &["hp", "12450"], adv, m);
        render_chained_row(codec, &mut img, 2, 1 + 9 + row_h, "vitals", &["mp", "8200"], adv, m);

        // Render Box 2 rows (pb with empty stacks + pd with stacks)
        render_chained_row(
            codec,
            &mut img,
            2 + 92,
            1 + 9,
            "pb",
            &["奥术智慧", "", "28m"],
            adv,
            m,
        );
        render_chained_row(
            codec,
            &mut img,
            2 + 92,
            1 + 9 + row_h,
            "pd",
            &["寒冰箭", "2", "4.2s"],
            adv,
            m,
        );

        let mut dec = GlyphDecoder::new();
        let d1 = dec.decode_frame(&img, &boxes).expect("frame 1 must emit delta");
        assert!(d1.available);
        assert_eq!(d1.rev, 1);
        assert!(d1.updated["vitals"].complete);
        assert_eq!(
            d1.updated["vitals"].rows,
            vec![
                vec![Some("hp".into()), Some("12450".into())],
                vec![Some("mp".into()), Some("8200".into())],
            ]
        );
        assert!(d1.updated["pb"].complete);
        assert_eq!(
            d1.updated["pb"].rows,
            vec![vec![Some("奥术智慧".into()), Some("".into()), Some("28m".into())]]
        );
        assert!(d1.updated["pd"].complete);
        assert_eq!(
            d1.updated["pd"].rows,
            vec![vec![Some("寒冰箭".into()), Some("2".into()), Some("4.2s".into())]]
        );

        // Frame 2: IDENTICAL pixels -> 100% dirty-rect cache hit + 0 bytes IPC (None)!
        assert!(dec.decode_frame(&img, &boxes).is_none());
        let (hits, misses) = dec.cache_stats();
        assert_eq!(hits, 2);
        assert_eq!(misses, 2);

        // Frame 3: Only "vitals" hp changes ("12450" -> "11900")!
        // "player_auras" must hit pixel cache (0ms skip) and NOT appear in delta!
        for dy in 0..row_h {
            for dx in 0..88 {
                img.set_pixel(2 + dx, 1 + 9 + dy, [30, 40, 50]);
            }
        }
        render_chained_row(codec, &mut img, 2, 1 + 9, "vitals", &["hp", "11900"], adv, m);
        let d3 = dec.decode_frame(&img, &boxes).expect("frame 3 must emit vitals delta");
        assert_eq!(d3.base_rev, 1);
        assert_eq!(d3.rev, 2);
        assert_eq!(d3.updated.len(), 1);
        assert!(d3.updated.contains_key("vitals"));
        assert!(!d3.updated.contains_key("pb"));
        assert_eq!(d3.updated["vitals"].rows[0][1].as_deref(), Some("11900"));
        let (hits2, misses2) = dec.cache_stats();
        assert_eq!(hits2, 3); // player_auras skipped via pixel hash!
        assert_eq!(misses2, 3);
    }
}
