use wb_types::tray::TrayIconState;

pub const ICON_SIZE: u32 = 32;

const OUTLINE: [u8; 3] = [18, 24, 33];
const INTERACTIVE_BADGE: [u8; 3] = [7, 29, 59];
const INTERACTIVE_ARROW: [u8; 3] = [240, 251, 255];

/// Render a tray icon as row-major RGBA pixels with a transparent background.
pub fn render_icon(state: TrayIconState) -> Vec<u8> {
    let center = ICON_SIZE as f32 / 2.0;
    let mut pixels = Vec::with_capacity((ICON_SIZE * ICON_SIZE * 4) as usize);

    for row in 0..ICON_SIZE {
        for col in 0..ICON_SIZE {
            let mut rgb = [0u16; 3];
            let mut coverage = 0u16;

            // Sample four points per pixel to soften the edge without blurring the glyph.
            for dy in [0.25, 0.75] {
                for dx in [0.25, 0.75] {
                    let x = col as f32 + dx - center;
                    let y = row as f32 + dy - center;
                    if let Some(color) = sample_color(state, x, y) {
                        coverage += 1;
                        for (channel, sample) in rgb.iter_mut().zip(color) {
                            *channel += u16::from(sample);
                        }
                    }
                }
            }

            if coverage == 0 {
                pixels.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let [r, g, b] = rgb.map(|channel| (channel / coverage) as u8);
                let alpha = ((coverage * 255 + 2) / 4) as u8;
                pixels.extend_from_slice(&[r, g, b, alpha]);
            }
        }
    }

    pixels
}

fn sample_color(state: TrayIconState, x: f32, y: f32) -> Option<[u8; 3]> {
    let radius_squared = x * x + y * y;
    if radius_squared > 14.5 * 14.5 {
        return None;
    }
    if radius_squared > 13.0 * 13.0 {
        return Some(OUTLINE);
    }

    let color = match state {
        TrayIconState::Idle => {
            if radius_squared <= 8.5 * 8.5 && radius_squared > 2.5 * 2.5 {
                OUTLINE
            } else {
                [153, 163, 175]
            }
        }
        TrayIconState::Searching => {
            let dot = [-6.0, 0.0, 6.0].into_iter().any(|center| {
                let dx = x - center;
                dx * dx + y * y <= 2.0 * 2.0
            });
            if dot {
                OUTLINE
            } else {
                [252, 188, 57]
            }
        }
        TrayIconState::LockedReadOnly => {
            let shackle_radius = x * x + (y + 2.0) * (y + 2.0);
            let shackle = y < 0.0 && (2.5 * 2.5..=5.0 * 5.0).contains(&shackle_radius);
            let body = x.abs() <= 5.5 && (-1.0..=6.5).contains(&y);
            if shackle || body {
                OUTLINE
            } else {
                [47, 204, 139]
            }
        }
        TrayIconState::LockedInteractive => {
            let arrow_head = (-6.5..=0.5).contains(&y) && x.abs() <= y + 6.5;
            let arrow_shaft = x.abs() <= 2.25 && (0.0..=5.5).contains(&y);
            if arrow_head || arrow_shaft {
                INTERACTIVE_ARROW
            } else if radius_squared <= 8.0 * 8.0 {
                INTERACTIVE_BADGE
            } else {
                [68, 201, 252]
            }
        }
        TrayIconState::Error => {
            let x = x.abs();
            let y = y.abs();
            if x.max(y) <= 5.5 && (x - y).abs() <= 1.8 {
                [255, 246, 248]
            } else {
                [225, 52, 86]
            }
        }
    };
    Some(color)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn all_states_produce_distinct_32_by_32_rgba_icons() {
        let mut rendered = HashSet::new();
        for state in [
            TrayIconState::Idle,
            TrayIconState::Searching,
            TrayIconState::LockedReadOnly,
            TrayIconState::LockedInteractive,
            TrayIconState::Error,
        ] {
            let pixels = render_icon(state);
            assert_eq!(pixels.len(), 32 * 32 * 4);
            assert_eq!(&pixels[..4], &[0, 0, 0, 0]);
            assert!(pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] == 255));
            assert!(rendered.insert(pixels), "duplicate signature for {state:?}");
        }
    }

    #[test]
    fn interactive_icon_has_an_inner_badge_and_arrow() {
        let pixels = render_icon(TrayIconState::LockedInteractive);
        let pixel_at = |x, y| {
            let offset = (y * ICON_SIZE as usize + x) * 4;
            &pixels[offset..offset + 4]
        };
        assert_eq!(pixel_at(16, 16), &[240, 251, 255, 255]);
        assert_eq!(pixel_at(22, 17), &[7, 29, 59, 255]);
        assert_eq!(pixel_at(26, 16), &[68, 201, 252, 255]);
    }
}
