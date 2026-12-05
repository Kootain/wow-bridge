//! Native macOS capture. ScreenCaptureKit tracks the WoW window on macOS 14+.
//! CoreGraphics retains the display capture path for older systems and desktop capture.

#![cfg(target_os = "macos")]

mod window;

use core::ffi::c_void;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use wb_types::capture::{CaptureBackend, CaptureConfig, Region, RgbImage, WindowInfo};
use wb_types::{WbError, WbResult};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGMainDisplayID() -> u32;
    fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayIsActive(display: u32) -> u32;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGDisplayCopyDisplayMode(display: u32) -> *mut c_void;
    fn CGDisplayModeGetWidth(mode: *mut c_void) -> usize;
    fn CGDisplayModeGetHeight(mode: *mut c_void) -> usize;
    fn CGDisplayModeGetPixelWidth(mode: *mut c_void) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: *mut c_void) -> usize;
    fn CGDisplayModeRelease(mode: *mut c_void);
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
    display_id: Option<u32>,
}

struct DisplayMode {
    width: u32,
    height: u32,
    scale_x: f64,
    scale_y: f64,
}

impl DisplayMode {
    fn read(id: u32) -> WbResult<Self> {
        unsafe {
            let mode = CGDisplayCopyDisplayMode(id);
            if mode.is_null() {
                return Err(WbError::CaptureTransient(
                    format!("mode unavailable for display {id}"),
                ));
            }
            let points_w = CGDisplayModeGetWidth(mode);
            let points_h = CGDisplayModeGetHeight(mode);
            let width = CGDisplayModeGetPixelWidth(mode) as u32;
            let height = CGDisplayModeGetPixelHeight(mode) as u32;
            CGDisplayModeRelease(mode);
            if width == 0 || height == 0 || points_w == 0 || points_h == 0 {
                return Err(WbError::CaptureTransient(format!("empty mode for display {id}")));
            }
            Ok(Self {
                width,
                height,
                scale_x: f64::from(width) / points_w as f64,
                scale_y: f64::from(height) / points_h as f64,
            })
        }
    }
}

fn active_displays() -> WbResult<Vec<u32>> {
    let mut count = 0;
    let check = |code| {
        if code == 0 {
            Ok(())
        } else {
            Err(WbError::CaptureTransient(format!("CGGetActiveDisplayList failed: {code}")))
        }
    };
    unsafe {
        check(CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut count))?;
        let mut displays = vec![0; count as usize];
        if count > 0 {
            check(CGGetActiveDisplayList(count, displays.as_mut_ptr(), &mut count))?;
            displays.truncate(count as usize);
        }
        Ok(displays)
    }
}

fn next_display(active: &[u32], previous: Option<u32>) -> Option<u32> {
    let next = active.iter().position(|id| Some(*id) == previous)
        .and_then(|index| active.get(index + 1));
    next.or_else(|| active.first()).copied()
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

fn check_permission() -> WbResult<()> {
    if unsafe { CGPreflightScreenCaptureAccess() } {
        Ok(())
    } else {
        Err(WbError::PermissionDenied("macOS Screen Recording permission required".into()))
    }
}

pub(super) fn create_backend(config: &CaptureConfig) -> WbResult<Box<dyn CaptureBackend>> {
    if !config.window_title.is_empty() && window::available() {
        check_permission()?;
        return Ok(Box::new(window::WindowCapture::new(config)?));
    }
    Ok(Box::new(MacOsCapture::new(config)?))
}

impl MacOsCapture {
    pub fn new(config: &CaptureConfig) -> WbResult<Self> {
        check_permission()?;
        Ok(Self {
            window_title: config.window_title.clone(),
            display_id: None,
        })
    }

    fn selected_display(&self) -> u32 {
        self.display_id.unwrap_or_else(|| unsafe { CGMainDisplayID() })
    }
}

impl CaptureBackend for MacOsCapture {
    fn request_foreground(&mut self) -> bool {
        extern "C" {
            fn wb_focus_game() -> bool;
        }
        unsafe { wb_focus_game() }
    }

    fn backend_name(&self) -> &'static str {
        "macos-coregraphics-retina"
    }

    fn grab(&mut self, region: Option<Region>) -> WbResult<RgbImage> {
        unsafe {
            if !CGPreflightScreenCaptureAccess() {
                return Err(WbError::PermissionDenied("Screen Recording".into()));
            }
            let id = self.selected_display();
            let display = DisplayMode::read(id)?;
            let r = region.unwrap_or(Region {
                x: 0,
                y: 0,
                width: display.width,
                height: display.height,
            });
            let right = i64::from(r.x) + i64::from(r.width);
            let bottom = i64::from(r.y) + i64::from(r.height);
            if r.x < 0
                || r.y < 0
                || r.width == 0
                || r.height == 0
                || right > i64::from(display.width)
                || bottom > i64::from(display.height)
            {
                return Err(WbError::CaptureOutOfBounds(format!(
                    "invalid macOS region {r:?}"
                )));
            }
            // Convert physical pixels to logical points (floor start / ceil end for Retina exactness)
            let lx0 = (f64::from(r.x) / display.scale_x).floor();
            let ly0 = (f64::from(r.y) / display.scale_y).floor();
            let lx1 = (right as f64 / display.scale_x).ceil();
            let ly1 = (bottom as f64 / display.scale_y).ceil();

            let cg_img = CGDisplayCreateImageForRect(
                id,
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

            let dx = (f64::from(r.x) - (lx0 * display.scale_x).round()).max(0.0) as usize;
            let dy = (f64::from(r.y) - (ly0 * display.scale_y).round()).max(0.0) as usize;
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
        let id = self.selected_display();
        if unsafe { CGDisplayIsActive(id) } == 0 {
            return Ok(None);
        }
        // Mouse events use global Quartz points, including negative display origins.
        // Optical coordinates remain display-local physical pixels in grab().
        let bounds = unsafe { CGDisplayBounds(id) };
        Ok(Some(WindowInfo {
            title: self.window_title.clone(),
            client_rect: Region {
                x: bounds.origin.x.round() as i32,
                y: bounds.origin.y.round() as i32,
                width: bounds.size.width.round() as u32,
                height: bounds.size.height.round() as u32,
            },
            is_foreground: wow_is_frontmost(),
        }))
    }

    fn next_search_target(&mut self) -> WbResult<Option<WindowInfo>> {
        let active = active_displays()?;
        self.display_id = next_display(&active, self.display_id);
        tracing::trace!(?active, display = ?self.display_id, "selecting beacon search display");
        if self.display_id.is_none() {
            return Ok(None);
        }
        self.window_info()
    }

    fn screen_size(&mut self) -> WbResult<(u32, u32)> {
        let display = DisplayMode::read(self.selected_display())?;
        Ok((display.width, display.height))
    }
}

#[cfg(test)]
mod tests {
    use super::next_display;

    #[test]
    fn searches_active_displays_across_hotplug_and_main_display_changes() {
        assert_eq!(next_display(&[11, 22, 33], None), Some(11));
        assert_eq!(next_display(&[11, 22, 33], Some(11)), Some(22));
        assert_eq!(next_display(&[22, 11, 33], Some(11)), Some(33));
        assert_eq!(next_display(&[22, 11, 33], Some(33)), Some(22));
        assert_eq!(next_display(&[22], Some(11)), Some(22));
        assert_eq!(next_display(&[], Some(22)), None);
        assert_eq!(next_display(&[44], None), Some(44));
    }
}
