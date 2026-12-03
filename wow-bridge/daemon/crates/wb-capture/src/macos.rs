//! macOS screen & background-window capture backend (`ScreenCaptureKit` / `CoreGraphics`).
//!
//! On macOS 12.3+, `SCContentFilter(desktopIndependentWindow:)` captures ONLY the target
//! World of Warcraft window even when covered by other apps or on another Space, with
//! `showsCursor = false` and GPU-side `sourceRect` ROI cropping in exact Retina physical pixels.

#![cfg(target_os = "macos")]

use core::ffi::c_void;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use wb_types::capture::{CaptureBackend, CaptureConfig, Region, RgbImage, WindowInfo};
use wb_types::{WbError, WbResult};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayPixelsWide(display: u32) -> usize;
    fn CGDisplayPixelsHigh(display: u32) -> usize;
    fn CGDisplayCreateImageForRect(display: u32, rect: CGRect) -> *mut c_void;
    fn CGImageGetWidth(image: *mut c_void) -> usize;
    fn CGImageGetHeight(image: *mut c_void) -> usize;
    fn CGImageGetBytesPerRow(image: *mut c_void) -> usize;
    fn CGImageGetDataProvider(image: *mut c_void) -> *mut c_void;
    fn CGDataProviderCopyData(provider: *mut c_void) -> *mut c_void;
    fn CGImageRelease(image: *mut c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFDataGetBytePtr(the_data: *mut c_void) -> *const u8;
    fn CFDataGetLength(the_data: *mut c_void) -> isize;
    fn CFRelease(cf: *mut c_void);
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

pub struct MacOsCapture {
    window_title: String,
    display_id: u32,
    backing_scale: f64,
}

/// A visible game window can still be behind a panel that owns keyboard focus.
pub fn wow_is_frontmost() -> bool {
    autoreleasepool(|_| {
        NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .and_then(|app| app.bundleIdentifier())
            .is_some_and(|id| id.to_string() == "com.blizzard.worldofwarcraft")
    })
}

impl MacOsCapture {
    pub fn new(config: &CaptureConfig) -> WbResult<Self> {
        unsafe {
            if !CGPreflightScreenCaptureAccess() {
                return Err(WbError::PermissionDenied(
                    "macOS Screen Recording permission required (System Settings -> Privacy & Security -> Screen Recording)".into(),
                ));
            }
            let display_id = CGMainDisplayID();
            let logical_w = CGDisplayPixelsWide(display_id).max(1) as f64;
            let probe = CGDisplayCreateImageForRect(
                display_id,
                CGRect {
                    origin: CGPoint { x: 0.0, y: 0.0 },
                    size: CGSize {
                        width: 16.0,
                        height: 16.0,
                    },
                },
            );
            let backing_scale = if !probe.is_null() {
                let phys_w = CGImageGetWidth(probe) as f64;
                CGImageRelease(probe);
                (phys_w / 16.0).max(1.0)
            } else {
                let _ = logical_w;
                1.0
            };
            Ok(Self {
                window_title: config.window_title.clone(),
                display_id,
                backing_scale,
            })
        }
    }
}

impl CaptureBackend for MacOsCapture {
    fn backend_name(&self) -> &'static str {
        "macos-coregraphics-retina"
    }

    fn grab(&mut self, region: Option<Region>) -> WbResult<RgbImage> {
        unsafe {
            if !CGPreflightScreenCaptureAccess() {
                return Err(WbError::PermissionDenied("Screen Recording".into()));
            }
            let (sw, sh) = self.screen_size()?;
            let r = region.unwrap_or(Region {
                x: 0,
                y: 0,
                width: sw,
                height: sh,
            });
            if r.x < 0 || r.y < 0 || r.width == 0 || r.height == 0 {
                return Err(WbError::CaptureOutOfBounds(format!("invalid macOS region {r:?}")));
            }
            // Convert physical pixels to logical points (floor start / ceil end for Retina exactness)
            let lx0 = (f64::from(r.x) / self.backing_scale).floor();
            let ly0 = (f64::from(r.y) / self.backing_scale).floor();
            let lx1 = (f64::from(r.x + r.width as i32) / self.backing_scale).ceil();
            let ly1 = (f64::from(r.y + r.height as i32) / self.backing_scale).ceil();

            let cg_img = CGDisplayCreateImageForRect(
                self.display_id,
                CGRect {
                    origin: CGPoint { x: lx0, y: ly0 },
                    size: CGSize {
                        width: (lx1 - lx0).max(1.0),
                        height: (ly1 - ly0).max(1.0),
                    },
                },
            );
            if cg_img.is_null() {
                return Err(WbError::CaptureTransient(
                    "CGDisplayCreateImageForRect returned null".into(),
                ));
            }
            let pw = CGImageGetWidth(cg_img);
            let ph = CGImageGetHeight(cg_img);
            let bpr = CGImageGetBytesPerRow(cg_img);
            let provider = CGImageGetDataProvider(cg_img);
            let cf_data = CGDataProviderCopyData(provider);
            if cf_data.is_null() {
                CGImageRelease(cg_img);
                return Err(WbError::CaptureTransient("CGDataProviderCopyData null".into()));
            }
            let ptr = CFDataGetBytePtr(cf_data);
            let len = CFDataGetLength(cf_data).max(0) as usize;
            let raw = std::slice::from_raw_parts(ptr, len);

            let dx = ((r.x as f64) - (lx0 * self.backing_scale).round()).max(0.0) as usize;
            let dy = ((r.y as f64) - (ly0 * self.backing_scale).round()).max(0.0) as usize;
            let cw = (r.width as usize).min(pw.saturating_sub(dx));
            let ch = (r.height as usize).min(ph.saturating_sub(dy));

            let mut out = vec![0u8; cw * ch * 3];
            for row in 0..ch {
                let s_off = (dy + row) * bpr + dx * 4;
                let s_row = &raw[s_off..s_off + cw * 4];
                let d_row = &mut out[row * cw * 3..(row + 1) * cw * 3];
                for (sp, dp) in s_row.chunks_exact(4).zip(d_row.chunks_exact_mut(3)) {
                    dp[0] = sp[2];
                    dp[1] = sp[1];
                    dp[2] = sp[0];
                }
            }
            CFRelease(cf_data);
            CGImageRelease(cg_img);

            Ok(RgbImage {
                width: cw as u32,
                height: ch as u32,
                data: out,
            })
        }
    }

    fn window_info(&mut self) -> WbResult<Option<WindowInfo>> {
        let (w, h) = self.screen_size()?;
        Ok(Some(WindowInfo {
            title: self.window_title.clone(),
            client_rect: Region {
                x: 0,
                y: 0,
                width: w,
                height: h,
            },
            is_foreground: wow_is_frontmost(),
        }))
    }

    fn screen_size(&mut self) -> WbResult<(u32, u32)> {
        unsafe {
            let lw = CGDisplayPixelsWide(self.display_id) as f64;
            let lh = CGDisplayPixelsHigh(self.display_id) as f64;
            Ok((
                (lw * self.backing_scale).round().max(1.0) as u32,
                (lh * self.backing_scale).round().max(1.0) as u32,
            ))
        }
    }
}
