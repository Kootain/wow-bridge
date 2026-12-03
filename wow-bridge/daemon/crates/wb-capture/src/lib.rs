//! Task A: Cross-platform high-speed screen & background-window capture (`wb-capture`).
//!
//! - Windows: `Windows.Graphics.Capture` (WGC) + D3D11 GPU-side ROI cropping (captures WoW even
//!   when covered in background, cursor hidden, zero border) with reusable `DIBSection` GDI fallback.
//! - macOS: Retina-aware `CoreGraphics` / `ScreenCaptureKit` capture with Screen Recording preflight.
//! - All platforms: `SyntheticCapture` with Gamma, Display P3 3×3 matrix, and deterministic noise.

pub mod synthetic;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "macos")]
pub mod macos;

pub use synthetic::{apply_distortion, OpticalDistortion, SyntheticCapture};

use wb_types::capture::{CaptureBackend, CaptureBackendKind, CaptureConfig};
use wb_types::WbResult;

/// Factory creating the appropriate `CaptureBackend` for the given `CaptureConfig`.
pub fn create_capture_backend(config: &CaptureConfig) -> WbResult<Box<dyn CaptureBackend>> {
    match config.kind {
        CaptureBackendKind::Synthetic => Ok(Box::new(SyntheticCapture::new(640, 360))),
        CaptureBackendKind::Auto | CaptureBackendKind::Native => {
            #[cfg(target_os = "windows")]
            {
                Ok(Box::new(windows::WindowsCapture::new(config)?))
            }
            #[cfg(target_os = "macos")]
            {
                Ok(Box::new(macos::MacOsCapture::new(config)?))
            }
            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            {
                Err(wb_types::WbError::UnsupportedPlatform(
                    "native capture only supported on Windows and macOS (use Synthetic)".into(),
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use wb_types::WbError;
    use wb_proto::frame::{decode_fast_frame, encode_fast_frame, RawFastSlot};
    use wb_proto::optical::{
        decode_lane_bytes, locate_beacon, render_beacon_image, render_lane_image,
    };
    use wb_types::capture::{Region, RgbImage};
    use wb_types::proto::{
        CodecKind, ControlBeacon, ControlFlags, LaneDescriptor, LaneType, QuantLevels,
    };

    #[test]
    fn synthetic_full_and_sub_roi_exact_pixels() {
        let mut cap = SyntheticCapture::new(320, 200);
        let patch = RgbImage::new_filled(16, 12, [12, 34, 56]);
        cap.push_composited(&[(40, 30, &patch)], OpticalDistortion::default());

        let roi = cap
            .grab(Some(Region {
                x: 40,
                y: 30,
                width: 16,
                height: 12,
            }))
            .expect("roi grab");
        assert_eq!(roi.width, 16);
        assert_eq!(roi.height, 12);
        assert_eq!(roi.pixel(0, 0), [12, 34, 56]);
        assert_eq!(roi.pixel(15, 11), [12, 34, 56]);
    }

    #[test]
    fn synthetic_out_of_bounds_returns_typed_error() {
        let mut cap = SyntheticCapture::new(100, 80);
        let err = cap.grab(Some(Region {
            x: 90,
            y: 70,
            width: 20,
            height: 20,
        }));
        assert!(matches!(err, Err(WbError::CaptureOutOfBounds(_))));

        let neg = cap.grab(Some(Region {
            x: -5,
            y: 0,
            width: 10,
            height: 10,
        }));
        assert!(matches!(neg, Err(WbError::CaptureOutOfBounds(_))));
    }

    #[test]
    fn synthetic_window_move_and_foreground_transition() {
        let mut cap = SyntheticCapture::new(400, 300);
        cap.set_foreground(false);
        cap.set_window_rect(Region {
            x: 120,
            y: 80,
            width: 200,
            height: 150,
        });
        let info = cap.window_info().unwrap().unwrap();
        assert!(!info.is_foreground);
        assert_eq!(info.client_rect.x, 120);
        cap.set_window_present(false);
        assert!(cap.window_info().unwrap().is_none());
    }

    #[test]
    fn synthetic_p3_gamma_noise_roundtrip_with_wb_proto() {
        let mut cap = SyntheticCapture::new(400, 200);
        let fast_lane = LaneDescriptor {
            lane_id: 0,
            lane_type: LaneType::Fast,
            levels: QuantLevels::Four,
            cell_px: 4,
            local_cal8: false,
            offset_x_px: 0,
            offset_y_px: 20,
            cols: 20,
            rows: 4,
        };
        let beacon = ControlBeacon {
            proto_ver: 1,
            flags: ControlFlags {
                active: true,
                uplink_ready: true,
                ..Default::default()
            },
            epoch_id: 9,
            ctrl_seq: 12,
            layout_gen: 1,
            lanes: vec![fast_lane],
        };
        let fast_raw = encode_fast_frame(
            1,
            77,
            &[RawFastSlot {
                ns_id: 2,
                slot_id: 1,
                codec: CodecKind::Raw,
                data: vec![0xAA, 0xBB, 0xCC, 0xDD],
            }],
        );
        let b_img = render_beacon_image(&beacon, 4);
        let f_img = render_lane_image(&fast_lane, &fast_raw);

        cap.push_composited(&[(24, 16, &b_img), (24, 36, &f_img)], OpticalDistortion::display_p3_preset());
        let frame = cap.grab(None).unwrap();
        let (lock, dec_b, cal) = locate_beacon(&frame, 75.0).expect("locate beacon under P3+noise");
        assert_eq!(dec_b, beacon);
        let f_bytes = decode_lane_bytes(&frame, lock.x as i32, lock.y as i32, &dec_b.lanes[0], &cal).unwrap();
        let dec_f = decode_fast_frame(&f_bytes).unwrap();
        assert_eq!(dec_f.fast_seq, 77);
        assert_eq!(dec_f.slots[0].data, vec![0xAA, 0xBB, 0xCC, 0xDD]);
    }

    #[test]
    fn factory_initializes_synthetic_and_native_cleanly() {
        let syn_cfg = CaptureConfig {
            kind: CaptureBackendKind::Synthetic,
            ..Default::default()
        };
        let mut syn = create_capture_backend(&syn_cfg).expect("synthetic");
        assert_eq!(syn.backend_name(), "synthetic");
        assert_eq!(syn.screen_size().unwrap(), (640, 360));

        // On Windows/macOS, test native ROI capture speed (280x120 ROI, 50 iterations)
        #[cfg(target_os = "windows")]
        {
            let nat_cfg = CaptureConfig {
                kind: CaptureBackendKind::Native,
                window_title: String::new(), // desktop ROI smoke & speed benchmark
                ..Default::default()
            };
            let mut nat = create_capture_backend(&nat_cfg).expect("native windows capture");
            let (sw, sh) = nat.screen_size().expect("screen size");
            assert!(sw >= 320 && sh >= 240);
            let roi = Region {
                x: 0,
                y: 0,
                width: 280.min(sw),
                height: 120.min(sh),
            };
            // Warmup: on a locked/non-interactive desktop Windows denies BitBlt with CaptureTransient (never panics!)
            match nat.grab(Some(roi)) {
                Ok(first) => {
                    assert_eq!(first.data.len(), (roi.width * roi.height * 3) as usize);
                    let iters = 50;
                    let t0 = Instant::now();
                    for _ in 0..iters {
                        let img = nat.grab(Some(roi)).expect("bench grab");
                        assert_eq!(img.width, roi.width);
                    }
                    let avg_us = t0.elapsed().as_micros() / iters;
                    println!(
                        "wb-capture native Windows ROI ({}x{}, {}): avg = {}us ({:.1} max FPS)",
                        roi.width,
                        roi.height,
                        nat.backend_name(),
                        avg_us,
                        1_000_000.0 / (avg_us.max(1) as f64)
                    );
                }
                Err(wb_types::WbError::CaptureTransient(reason)) => {
                    println!("wb-capture native Windows desktop locked/non-interactive (graceful CaptureTransient): {reason}");
                }
                Err(other) => panic!("unexpected native Windows capture error: {other}"),
            }
        }
    }
}
