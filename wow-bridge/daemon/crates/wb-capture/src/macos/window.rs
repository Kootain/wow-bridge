//! Window-local physical pixels for the decoder, global Quartz points for input.

use super::{CGRect, CGSize};
use std::ffi::{c_char, c_void, CStr, CString};
use std::mem::MaybeUninit;
use std::ptr::NonNull;
use wb_types::capture::{
    CaptureBackend, CaptureConfig, Region, RgbImage, WindowInfo, DEFAULT_WINDOW_TITLE,
};
use wb_types::{WbError, WbResult};

extern "C" {
    fn wb_window_focus(handle: *mut c_void) -> bool;
    fn wb_window_available() -> bool;
    fn wb_window_create(title: *const c_char, fps: i32) -> *mut c_void;
    fn wb_window_destroy(handle: *mut c_void);
    fn wb_window_info(
        handle: *mut c_void,
        bounds: *mut CGRect,
        pixels: *mut CGSize,
        foreground: *mut bool,
        text: *mut c_char,
        capacity: usize,
    ) -> i32;
    fn wb_window_take_frame(handle: *mut c_void) -> *mut c_void;

    fn CVPixelBufferGetWidth(buffer: *mut c_void) -> usize;
    fn CVPixelBufferGetHeight(buffer: *mut c_void) -> usize;
    fn CVPixelBufferGetBytesPerRow(buffer: *mut c_void) -> usize;
    fn CVPixelBufferLockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(buffer: *mut c_void) -> *const u8;
    fn CVPixelBufferRelease(buffer: *mut c_void);
}

pub(super) fn available() -> bool {
    unsafe { wb_window_available() }
}

struct Frame(NonNull<c_void>);

impl Drop for Frame {
    fn drop(&mut self) {
        unsafe { CVPixelBufferRelease(self.0.as_ptr()) }
    }
}

impl Frame {
    fn read(&self, region: Option<Region>) -> WbResult<RgbImage> {
        const READ_ONLY: u64 = 1;
        let buffer = self.0.as_ptr();
        // The stream is configured for packed 32BGRA. Retaining the buffer keeps
        // the IOSurface alive across both ROI reads of a single optical tick.
        unsafe {
            let width = CVPixelBufferGetWidth(buffer);
            let height = CVPixelBufferGetHeight(buffer);
            let stride = CVPixelBufferGetBytesPerRow(buffer);
            let len = stride
                .checked_mul(height)
                .filter(|&n| n <= isize::MAX as usize)
                .ok_or_else(|| WbError::CaptureTransient("invalid window surface size".into()))?;
            if CVPixelBufferLockBaseAddress(buffer, READ_ONLY) != 0 {
                return Err(WbError::CaptureTransient(
                    "could not lock window surface".into(),
                ));
            }
            let base = CVPixelBufferGetBaseAddress(buffer);
            let image = if base.is_null() {
                Err(WbError::CaptureTransient("empty window surface".into()))
            } else {
                copy_rgb(
                    std::slice::from_raw_parts(base, len),
                    stride,
                    width,
                    height,
                    region,
                )
            };
            CVPixelBufferUnlockBaseAddress(buffer, READ_ONLY);
            image
        }
    }
}

fn copy_rgb(
    bgra: &[u8],
    stride: usize,
    width: usize,
    height: usize,
    region: Option<Region>,
) -> WbResult<RgbImage> {
    let r = region.unwrap_or(Region {
        x: 0,
        y: 0,
        width: width as u32,
        height: height as u32,
    });
    if r.x < 0
        || r.y < 0
        || r.width == 0
        || r.height == 0
        || r.x as usize + r.width as usize > width
        || r.y as usize + r.height as usize > height
    {
        return Err(WbError::CaptureOutOfBounds(format!(
            "invalid window region {r:?} in {width}x{height}"
        )));
    }
    let w = r.width as usize;
    let h = r.height as usize;
    if width > stride / 4 || height > bgra.len() / stride {
        return Err(WbError::CaptureTransient(
            "invalid BGRA surface stride".into(),
        ));
    }
    let mut data = vec![0; w * h * 3];
    for (row, dst) in data.chunks_exact_mut(w * 3).enumerate() {
        let start = (r.y as usize + row) * stride + r.x as usize * 4;
        for (src, rgb) in bgra[start..start + w * 4]
            .chunks_exact(4)
            .zip(dst.chunks_exact_mut(3))
        {
            rgb.copy_from_slice(&[src[2], src[1], src[0]]);
        }
    }
    Ok(RgbImage {
        width: r.width,
        height: r.height,
        data,
    })
}

pub(super) struct WindowCapture {
    handle: NonNull<c_void>,
    frame: Option<Frame>,
    size: Option<(u32, u32)>,
}

// All stream state is confined to its native serial queue. Rust exclusively
// owns the retained handle and the single buffer used for reads.
unsafe impl Send for WindowCapture {}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        unsafe { wb_window_destroy(self.handle.as_ptr()) }
    }
}

impl WindowCapture {
    pub(super) fn new(config: &CaptureConfig) -> WbResult<Self> {
        let title = CString::new(config.window_title.as_str())
            .map_err(|_| WbError::CaptureTransient("invalid window title".into()))?;
        let fps = (config.target_fps.round() as i32).clamp(1, 240);
        let handle = NonNull::new(unsafe {
            wb_window_create(
                if config.window_title == DEFAULT_WINDOW_TITLE {
                    std::ptr::null()
                } else {
                    title.as_ptr()
                },
                fps,
            )
        })
        .ok_or_else(|| WbError::CaptureTransient("cannot create window capture".into()))?;
        Ok(Self {
            handle,
            frame: None,
            size: None,
        })
    }
}

impl CaptureBackend for WindowCapture {
    fn backend_name(&self) -> &'static str {
        "macos-screencapturekit-window"
    }

    fn request_foreground(&mut self) -> bool {
        unsafe { wb_window_focus(self.handle.as_ptr()) }
    }

    fn window_info(&mut self) -> WbResult<Option<WindowInfo>> {
        self.frame = None;
        self.size = None;
        let mut bounds = MaybeUninit::uninit();
        let mut pixels = MaybeUninit::uninit();
        let mut is_foreground = false;
        let mut text = [0 as c_char; 512];
        let state = unsafe {
            wb_window_info(
                self.handle.as_ptr(),
                bounds.as_mut_ptr(),
                pixels.as_mut_ptr(),
                &mut is_foreground,
                text.as_mut_ptr(),
                text.len(),
            )
        };
        if state == 0 {
            return Ok(None);
        }
        let text = unsafe { CStr::from_ptr(text.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        match state {
            -2 => Err(WbError::PermissionDenied(text)),
            1 => {
                // Both outputs are initialized only on a live snapshot.
                let (bounds, pixels) = unsafe { (bounds.assume_init(), pixels.assume_init()) };
                self.size = Some((pixels.width as u32, pixels.height as u32));
                Ok(Some(WindowInfo {
                    title: text,
                    is_foreground,
                    client_rect: Region {
                        x: bounds.origin.x.round() as i32,
                        y: bounds.origin.y.round() as i32,
                        width: bounds.size.width.round() as u32,
                        height: bounds.size.height.round() as u32,
                    },
                }))
            }
            _ => Err(WbError::CaptureTransient(text)),
        }
    }

    fn screen_size(&mut self) -> WbResult<(u32, u32)> {
        if self.size.is_none() {
            self.window_info()?;
        }
        self.size.ok_or(WbError::CapturePending)
    }

    fn grab(&mut self, region: Option<Region>) -> WbResult<RgbImage> {
        self.frame = NonNull::new(unsafe { wb_window_take_frame(self.handle.as_ptr()) }).map(Frame);
        self.regrab(region)
    }

    fn regrab(&mut self, region: Option<Region>) -> WbResult<RgbImage> {
        self.frame
            .as_ref()
            .ok_or(WbError::CapturePending)?
            .read(region)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn window_roi_reads_bgra_rows_without_retina_resampling_or_padding() {
        let rows = [
            0, 1, 2, 255, 3, 4, 5, 255, 99, 99, 99, 99, 6, 7, 8, 255, 9, 10, 11, 255, 99, 99, 99,
            99,
        ];
        let column = Region {
            x: 1,
            y: 0,
            width: 1,
            height: 2,
        };
        let image = copy_rgb(&rows, 12, 2, 2, Some(column)).unwrap();
        assert_eq!(image.data, [5, 4, 3, 11, 10, 9]);
        assert_eq!(copy_rgb(&rows, 12, 2, 2, None).unwrap().data.len(), 12);
        assert!(matches!(
            copy_rgb(&rows, 12, 2, 2, Some(Region { x: 2, ..column })),
            Err(WbError::CaptureOutOfBounds(_))
        ));
    }
}
