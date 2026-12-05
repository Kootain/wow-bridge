//! High-performance Windows screen & background-window capture backend.
//!
//! Architecture (optimized for sub-millisecond ROI latency + background/occluded capture):
//! 1. **Primary (`WgcWindowSession`)**: `Windows.Graphics.Capture` (`CreateForWindow`) + D3D11.
//!    - Captures ONLY the WoW window even when completely covered by other windows (not minimized).
//!    - Hides mouse cursor (`IsCursorCaptureEnabled = false`) and yellow border (`IsBorderRequired = false`).
//!    - Performs **GPU-side ROI cropping** via `ID3D11DeviceContext::CopySubresourceRegion` into a
//!      reusable `D3D11_USAGE_STAGING` texture, cutting PCIe GPU->CPU readback by >100x (~130KB vs 15MB).
//!    - Drains the 2-buffer `CreateFreeThreaded` frame pool to always read the freshest frame.
//! 2. **Fallback (`GdiReusableSurface`)**: Reusable `HDC` + top-down 32bpp `DIBSection` (`BitBlt`
//!    for desktop/foreground ROI, or `PrintWindow(PW_RENDERFULLCONTENT)` for background fallback)
//!    with zero per-frame GDI handle allocation.

#![cfg(target_os = "windows")]

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::Once;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};
use wb_types::capture::{CaptureBackend, CaptureConfig, Region, RgbImage, WindowInfo};
use wb_types::{WbError, WbResult};

use windows::core::{Interface, HSTRING};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BOX,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClientRect, GetForegroundWindow, GetSystemMetrics, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, IsIconic, IsWindow, IsWindowVisible, SM_CXSCREEN,
    SM_CYSCREEN,
};

static DPI_INIT: Once = Once::new();
static WINRT_INIT: Once = Once::new();

fn ensure_dpi_and_winrt() {
    DPI_INIT.call_once(|| unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    });
    WINRT_INIT.call_once(|| unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    });
}

/// Fast BGRA32 (row-strided) to tightly-packed RGB24 conversion.
#[inline]
fn bgra_strided_to_rgb24(src: &[u8], row_pitch: usize, width: usize, height: usize) -> Vec<u8> {
    let mut dst = vec![0u8; width * height * 3];
    for y in 0..height {
        let srow = &src[y * row_pitch..y * row_pitch + width * 4];
        let drow = &mut dst[y * width * 3..(y + 1) * width * 3];
        let (spixels, _) = srow.as_chunks::<4>();
        let (dpixels, _) = drow.as_chunks_mut::<3>();
        for (sp, dp) in spixels.iter().zip(dpixels.iter_mut()) {
            dp[0] = sp[2];
            dp[1] = sp[1];
            dp[2] = sp[0];
        }
    }
    dst
}

#[derive(Debug, Clone)]
struct TrackedWindow {
    hwnd: HWND,
    title: String,
    window_rect: Region,
    client_rect: Region,
    is_foreground: bool,
    is_minimized: bool,
}

impl TrackedWindow {
    fn client_offset_in_window(&self) -> (i32, i32) {
        (
            self.client_rect.x - self.window_rect.x,
            self.client_rect.y - self.window_rect.y,
        )
    }
}

struct EnumSearch {
    needles_lower: Vec<String>,
    found: Option<(HWND, String)>,
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let search = &mut *(lparam.0 as *mut EnumSearch);
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return BOOL(1);
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let got = GetWindowTextW(hwnd, &mut buf);
    if got <= 0 {
        return BOOL(1);
    }
    let title = OsString::from_wide(&buf[..got as usize])
        .to_string_lossy()
        .into_owned();
    let title_lower = title.to_lowercase();
    if search.needles_lower.iter().any(|n| title_lower.contains(n)) {
        search.found = Some((hwnd, title));
        return BOOL(0); // stop enumeration
    }
    BOOL(1)
}

fn find_window_by_title(title_substr: &str) -> Option<(HWND, String)> {
    let needles_lower: Vec<String> = title_substr
        .split('|')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if needles_lower.is_empty() {
        return None;
    }
    let mut search = EnumSearch {
        needles_lower,
        found: None,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_windows_cb), LPARAM(&mut search as *mut _ as isize));
    }
    search.found
}

// Window titles alone can also match a browser tab or a guide.
fn is_wow_process(hwnd: HWND) -> bool {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

    let mut pid = 0;
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    unsafe {
        if GetWindowThreadProcessId(hwnd, Some(&mut pid)) == 0 {
            return false;
        }
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(handle);
        if result.is_err() {
            return false;
        }
    }
    let path = OsString::from_wide(&path[..len as usize]);
    std::path::Path::new(&path)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            [
                "wow.exe",
                "wow-64.exe",
                "wowclassic.exe",
                "wowt.exe",
                "wowclassict.exe",
                "wowb.exe",
            ]
            .iter()
            .any(|game| name.eq_ignore_ascii_case(game))
        })
}

fn query_hwnd_geometry(hwnd: HWND, title: String) -> Option<TrackedWindow> {
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return None;
        }
        let is_minimized = IsIconic(hwnd).as_bool();
        let is_foreground = GetForegroundWindow() == hwnd;
        let mut wr = RECT::default();
        // Prefer DWMWA_EXTENDED_FRAME_BOUNDS (matches WGC surface bounds without invisible 7px shadow!)
        let dwm_ok = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut wr as *mut RECT as *mut core::ffi::c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok();
        if !dwm_ok && GetWindowRect(hwnd, &mut wr).is_err() {
            return None;
        }
        let mut cr = RECT::default();
        if GetClientRect(hwnd, &mut cr).is_err() {
            return None;
        }
        let mut tl = POINT { x: 0, y: 0 };
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut tl);
        let client_w = (cr.right - cr.left).max(0) as u32;
        let client_h = (cr.bottom - cr.top).max(0) as u32;
        let win_w = (wr.right - wr.left).max(0) as u32;
        let win_h = (wr.bottom - wr.top).max(0) as u32;
        Some(TrackedWindow {
            hwnd,
            title,
            window_rect: Region {
                x: wr.left,
                y: wr.top,
                width: win_w,
                height: win_h,
            },
            client_rect: Region {
                x: tl.x,
                y: tl.y,
                width: client_w,
                height: client_h,
            },
            is_foreground,
            is_minimized,
        })
    }
}

/// Reusable GPU-cropped `Windows.Graphics.Capture` session attached to a single `HWND`.
/// Captures the target window even when completely occluded by other windows in the background!
struct WgcWindowSession {
    hwnd: HWND,
    d3d_device: ID3D11Device,
    d3d_context: ID3D11DeviceContext,
    winrt_device: IDirect3DDevice,
    _item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    pool_size: SizeInt32,
    staging: Option<(u32, u32, ID3D11Texture2D)>,
    last_frame: Option<Direct3D11CaptureFrame>,
}

// SAFETY: `WgcWindowSession` is owned exclusively by one capture thread (`CaptureBackend: Send`).
// All D3D11 / WinRT free-threaded pool objects are accessed strictly via `&mut self`.
unsafe impl Send for WgcWindowSession {}

impl WgcWindowSession {
    fn create(hwnd: HWND) -> WbResult<Self> {
        unsafe {
            let mut d3d_device: Option<ID3D11Device> = None;
            let mut d3d_context: Option<ID3D11DeviceContext> = None;
            let feature_levels = [D3D_FEATURE_LEVEL_11_0];
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut d3d_device),
                None,
                Some(&mut d3d_context),
            )
            .map_err(|e| WbError::CaptureTransient(format!("D3D11CreateDevice failed: {e}")))?;

            let d3d_device = d3d_device
                .ok_or_else(|| WbError::CaptureTransient("D3D11 device missing".into()))?;
            let d3d_context = d3d_context
                .ok_or_else(|| WbError::CaptureTransient("D3D11 context missing".into()))?;

            let dxgi_device: IDXGIDevice = d3d_device
                .cast()
                .map_err(|e| WbError::CaptureTransient(format!("IDXGIDevice cast: {e}")))?;
            let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)
                .map_err(|e| WbError::CaptureTransient(format!("WinRT D3D11 device: {e}")))?;
            let winrt_device: IDirect3DDevice = inspectable
                .cast()
                .map_err(|e| WbError::CaptureTransient(format!("IDirect3DDevice cast: {e}")))?;

            let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(|e| WbError::CaptureTransient(format!("WGC interop factory: {e}")))?;
            let item: GraphicsCaptureItem = interop
                .CreateForWindow(hwnd)
                .map_err(|e| WbError::CaptureTransient(format!("WGC CreateForWindow: {e}")))?;
            let size = item
                .Size()
                .map_err(|e| WbError::CaptureTransient(format!("WGC item.Size: {e}")))?;
            if size.Width <= 0 || size.Height <= 0 {
                return Err(WbError::CaptureTransient("WGC item has zero size".into()));
            }

            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                size,
            )
            .map_err(|e| WbError::CaptureTransient(format!("WGC CreateFreeThreaded: {e}")))?;

            let session = pool
                .CreateCaptureSession(&item)
                .map_err(|e| WbError::CaptureTransient(format!("WGC CreateCaptureSession: {e}")))?;
            // Hide mouse cursor so hovering over color blocks never corrupts pixels
            let _ = session.SetIsCursorCaptureEnabled(false);
            // Disable yellow Windows capture border (Win11 / Win10 20H2+; ignored on older builds)
            let _ = session.SetIsBorderRequired(false);
            session
                .StartCapture()
                .map_err(|e| WbError::CaptureTransient(format!("WGC StartCapture: {e}")))?;

            debug!(
                width = size.Width,
                height = size.Height,
                "WGC background-capable window capture session started"
            );

            Ok(Self {
                hwnd,
                d3d_device,
                d3d_context,
                winrt_device,
                _item: item,
                pool,
                session,
                pool_size: size,
                staging: None,
                last_frame: None,
            })
        }
    }

    fn ensure_staging(&mut self, w: u32, h: u32) -> WbResult<ID3D11Texture2D> {
        if let Some((sw, sh, ref tex)) = self.staging {
            if sw == w && sh == h {
                return Ok(tex.clone());
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe {
            self.d3d_device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .map_err(|e| WbError::CaptureTransient(format!("CreateTexture2D staging: {e}")))?;
        }
        let tex = tex.ok_or_else(|| WbError::CaptureTransient("staging tex None".into()))?;
        self.staging = Some((w, h, tex.clone()));
        Ok(tex)
    }

    /// Recreate the D3D11 frame pool cleanly after releasing every held `Direct3D11CaptureFrame`.
    /// Per Microsoft WGC rules, holding a live frame across `Recreate()` can fail or stall the pool.
    fn recreate_pool(&mut self, new_size: SizeInt32) -> WbResult<()> {
        let old = self.pool_size;
        self.last_frame = None;
        self.staging = None;
        self.pool
            .Recreate(
                &self.winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                new_size,
            )
            .map_err(|e| {
                WbError::CaptureTransient(format!(
                    "WGC pool.Recreate({}x{} -> {}x{}) failed: {e}",
                    old.Width, old.Height, new_size.Width, new_size.Height
                ))
            })?;
        self.pool_size = new_size;
        info!(
            old_w = old.Width,
            old_h = old.Height,
            new_w = new_size.Width,
            new_h = new_size.Height,
            "WGC window resized; recreated frame pool"
        );
        Ok(())
    }

    /// Grab either the full window surface or a GPU-cropped sub-ROI (`win_local_roi` in window-local physical pixels).
    fn grab_window_roi(&mut self, win_local_roi: Option<(u32, u32, u32, u32)>) -> WbResult<RgbImage> {
        // 1. Check live `GraphicsCaptureItem::Size()` first so resizes are caught even before draining.
        if let Ok(item_sz) = self._item.Size() {
            if item_sz.Width > 0
                && item_sz.Height > 0
                && (item_sz.Width != self.pool_size.Width || item_sz.Height != self.pool_size.Height)
            {
                self.recreate_pool(item_sz)?;
            }
        }

        // 2. Drain pool to newest frame so latency stays minimal.
        let mut newest: Option<Direct3D11CaptureFrame> = None;
        while let Ok(f) = self.pool.TryGetNextFrame() {
            newest = Some(f);
        }
        if let Some(frame) = newest {
            let content_sz = frame.ContentSize().ok();
            let resized = content_sz.is_some_and(|sz| {
                sz.Width > 0
                    && sz.Height > 0
                    && (sz.Width != self.pool_size.Width || sz.Height != self.pool_size.Height)
            });
            if resized {
                let new_sz = content_sz.unwrap();
                // CRITICAL: Drop the pre-resize frame BEFORE calling pool.Recreate()!
                drop(frame);
                self.recreate_pool(new_sz)?;
            } else {
                self.last_frame = Some(frame);
            }
        }

        // 3. Wait briefly on first frame after startup or resize pool recreation.
        if self.last_frame.is_none() {
            let deadline = Instant::now() + Duration::from_millis(120);
            while Instant::now() < deadline {
                if let Ok(f) = self.pool.TryGetNextFrame() {
                    if let Ok(sz) = f.ContentSize() {
                        if sz.Width > 0
                            && sz.Height > 0
                            && (sz.Width != self.pool_size.Width || sz.Height != self.pool_size.Height)
                        {
                            drop(f);
                            self.recreate_pool(sz)?;
                            continue;
                        }
                    }
                    self.last_frame = Some(f);
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        let frame = self
            .last_frame
            .as_ref()
            .ok_or_else(|| WbError::CaptureTransient("WGC awaiting first frame".into()))?;

        let surface = frame
            .Surface()
            .map_err(|e| WbError::CaptureTransient(format!("WGC frame.Surface: {e}")))?;
        let access: IDirect3DDxgiInterfaceAccess = surface
            .cast()
            .map_err(|e| WbError::CaptureTransient(format!("IDirect3DDxgiInterfaceAccess: {e}")))?;
        let src_tex: ID3D11Texture2D = unsafe {
            access
                .GetInterface()
                .map_err(|e| WbError::CaptureTransient(format!("GetInterface ID3D11Texture2D: {e}")))?
        };

        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src_tex.GetDesc(&mut src_desc) };

        let (rx, ry, rw, rh) = match win_local_roi {
            Some((x, y, w, h)) => {
                if w == 0 || h == 0 || x >= src_desc.Width || y >= src_desc.Height {
                    return Err(WbError::CaptureOutOfBounds(format!(
                        "WGC ROI ({x},{y},{w}x{h}) outside {}x{}",
                        src_desc.Width, src_desc.Height
                    )));
                }
                (x, y, w.min(src_desc.Width - x), h.min(src_desc.Height - y))
            }
            None => (0, 0, src_desc.Width, src_desc.Height),
        };

        // GPU-side ROI crop: copies ONLY the tiny ROI across PCIe!
        let staging = self.ensure_staging(rw, rh)?;
        let src_box = D3D11_BOX {
            left: rx,
            top: ry,
            front: 0,
            right: rx + rw,
            bottom: ry + rh,
            back: 1,
        };

        unsafe {
            self.d3d_context
                .CopySubresourceRegion(&staging, 0, 0, 0, 0, &src_tex, 0, Some(&src_box));

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.d3d_context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| WbError::CaptureTransient(format!("D3D11 Map staging: {e}")))?;

            let row_pitch = mapped.RowPitch as usize;
            let slice_len = row_pitch * (rh as usize);
            let src_slice = std::slice::from_raw_parts(mapped.pData as *const u8, slice_len);
            let rgb = bgra_strided_to_rgb24(src_slice, row_pitch, rw as usize, rh as usize);
            self.d3d_context.Unmap(&staging, 0);

            Ok(RgbImage {
                width: rw,
                height: rh,
                data: rgb,
            })
        }
    }
}

impl Drop for WgcWindowSession {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// Reusable zero-allocation GDI `DIBSection` fallback for desktop or non-WGC grabs.
struct GdiReusableSurface {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits_ptr: *const u8,
    width: u32,
    height: u32,
}

unsafe impl Send for GdiReusableSurface {}

impl GdiReusableSurface {
    fn new(width: u32, height: u32) -> WbResult<Self> {
        unsafe {
            let screen_dc = GetDC(HWND(std::ptr::null_mut()));
            if screen_dc.is_invalid() {
                return Err(WbError::CaptureTransient("GetDC(NULL) failed".into()));
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            let _ = ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);
            if mem_dc.is_invalid() {
                return Err(WbError::CaptureTransient("CreateCompatibleDC failed".into()));
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| {
                    let _ = DeleteDC(mem_dc);
                    WbError::CaptureTransient(format!("CreateDIBSection failed: {e}"))
                })?;
            let old_obj = SelectObject(mem_dc, bitmap);
            Ok(Self {
                mem_dc,
                bitmap,
                old_obj,
                bits_ptr: bits as *const u8,
                width,
                height,
            })
        }
    }

    fn grab_screen_region(&self, x: i32, y: i32) -> WbResult<RgbImage> {
        unsafe {
            let screen_dc = GetDC(HWND(std::ptr::null_mut()));
            if screen_dc.is_invalid() {
                return Err(WbError::CaptureTransient("GetDC(NULL) failed".into()));
            }
            let res = BitBlt(
                self.mem_dc,
                0,
                0,
                self.width as i32,
                self.height as i32,
                screen_dc,
                x,
                y,
                SRCCOPY,
            );
            let _ = ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);
            res.map_err(|e| WbError::CaptureTransient(format!("BitBlt failed: {e}")))?;

            let row_pitch = (self.width as usize) * 4;
            let raw = std::slice::from_raw_parts(self.bits_ptr, row_pitch * (self.height as usize));
            Ok(RgbImage {
                width: self.width,
                height: self.height,
                data: bgra_strided_to_rgb24(raw, row_pitch, self.width as usize, self.height as usize),
            })
        }
    }

    /// Tier-2 background-capable window capture via `PrintWindow(PW_RENDERFULLCONTENT)`.
    fn grab_window_print(&self, hwnd: HWND) -> WbResult<RgbImage> {
        unsafe {
            // PW_RENDERFULLCONTENT = 0x00000002 (Win8.1+, captures DX11/DX12 DWM surface even when occluded)
            let ok = PrintWindow(hwnd, self.mem_dc, PRINT_WINDOW_FLAGS(2)).as_bool();
            if !ok {
                return Err(WbError::CaptureTransient("PrintWindow(PW_RENDERFULLCONTENT) failed".into()));
            }
            let row_pitch = (self.width as usize) * 4;
            let raw = std::slice::from_raw_parts(self.bits_ptr, row_pitch * (self.height as usize));
            Ok(RgbImage {
                width: self.width,
                height: self.height,
                data: bgra_strided_to_rgb24(raw, row_pitch, self.width as usize, self.height as usize),
            })
        }
    }
}

impl Drop for GdiReusableSurface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.old_obj);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

/// Windows native capture backend: prefers background-capable WGC GPU-ROI for the target window,
/// with zero-allocation GDI `DIBSection` fallback for full desktop / legacy scenarios.
pub struct WindowsCapture {
    window_title: String,
    cached_hwnd: Option<(HWND, String)>,
    last_enum_at: Instant,
    wgc: Option<WgcWindowSession>,
    wgc_disabled: bool,
    gdi: Option<GdiReusableSurface>,
}

unsafe impl Send for WindowsCapture {}

impl WindowsCapture {
    pub fn new(config: &CaptureConfig) -> WbResult<Self> {
        ensure_dpi_and_winrt();
        let _ = HSTRING::from("wb-init");
        Ok(Self {
            window_title: config.window_title.clone(),
            cached_hwnd: None,
            last_enum_at: Instant::now() - Duration::from_secs(10),
            wgc: None,
            wgc_disabled: false,
            gdi: None,
        })
    }

    fn resolve_window(&mut self) -> Option<TrackedWindow> {
        if let Some((hwnd, ref title)) = self.cached_hwnd {
            if let Some(info) = query_hwnd_geometry(hwnd, title.clone()) {
                return Some(info);
            }
            self.cached_hwnd = None;
            self.wgc = None;
        }
        if self.last_enum_at.elapsed() >= Duration::from_millis(500) {
            self.last_enum_at = Instant::now();
            self.cached_hwnd = find_window_by_title(&self.window_title);
        }
        if let Some((hwnd, ref title)) = self.cached_hwnd {
            return query_hwnd_geometry(hwnd, title.clone());
        }
        None
    }

    fn grab_via_gdi(&mut self, region: Option<Region>) -> WbResult<RgbImage> {
        let (sw, sh) = self.screen_size()?;
        let r = region.unwrap_or(Region {
            x: 0,
            y: 0,
            width: sw,
            height: sh,
        });
        if r.width == 0 || r.height == 0 {
            return Err(WbError::CaptureOutOfBounds("zero-sized capture region".into()));
        }
        let need_new = match self.gdi {
            Some(ref g) => g.width != r.width || g.height != r.height,
            None => true,
        };
        if need_new {
            self.gdi = Some(GdiReusableSurface::new(r.width, r.height)?);
        }
        self.gdi.as_ref().unwrap().grab_screen_region(r.x, r.y)
    }
}

impl CaptureBackend for WindowsCapture {
    fn backend_name(&self) -> &'static str {
        if self.wgc.is_some() {
            "windows-wgc-gpu-roi"
        } else {
            "windows-gdi-dib"
        }
    }

    fn grab(&mut self, region: Option<Region>) -> WbResult<RgbImage> {
        // If tracking a target window and WGC is available, capture ONLY that window directly
        // (works even when occluded/covered in background, with cursor hidden and GPU ROI crop!)
        if !self.wgc_disabled && !self.window_title.is_empty() {
            if let Some(win) = self.resolve_window() {
                if win.is_minimized {
                    return Err(WbError::CaptureTransient(
                        "target window is minimized (Windows pauses rendering when minimized; keep it unminimized behind other windows)".into(),
                    ));
                }
                let need_new_wgc = match self.wgc {
                    Some(ref s) => s.hwnd != win.hwnd,
                    None => true,
                };
                if need_new_wgc {
                    match WgcWindowSession::create(win.hwnd) {
                        Ok(sess) => self.wgc = Some(sess),
                        Err(e) => {
                            warn!(error = %e, "WGC init failed; falling back to reusable GDI");
                            self.wgc_disabled = true;
                        }
                    }
                }
                let mut drop_wgc = false;
                if let Some(ref mut sess) = self.wgc {
                    let (cx, cy) = win.client_offset_in_window();
                    let cx_u = cx.max(0) as u32;
                    let cy_u = cy.max(0) as u32;
                    let local_roi = match region {
                        Some(r) => {
                            // `region` is in the same coordinate space returned by `grab(None)`
                            // (target window client-area coordinates `(0..client_w, 0..client_h)`).
                            if r.x < 0 || r.y < 0 || r.width == 0 || r.height == 0 {
                                return Err(WbError::CaptureOutOfBounds(format!(
                                    "invalid window-client ROI {r:?}"
                                )));
                            }
                            let lx = cx_u + (r.x as u32);
                            let ly = cy_u + (r.y as u32);
                            Some((lx, ly, r.width, r.height))
                        }
                        None => {
                            // Full client area of the WoW window (strips titlebar/borders)
                            if win.client_rect.width > 0 && win.client_rect.height > 0 {
                                Some((cx_u, cy_u, win.client_rect.width, win.client_rect.height))
                            } else {
                                None
                            }
                        }
                    };
                    match sess.grab_window_roi(local_roi) {
                        Ok(img) => return Ok(img),
                        Err(WbError::CaptureOutOfBounds(e)) => {
                            return Err(WbError::CaptureOutOfBounds(e));
                        }
                        Err(e) => {
                            warn!(error = %e, "WGC frame grab failed; resetting WGC session and falling back for this frame");
                            drop_wgc = true;
                        }
                    }
                }
                if drop_wgc {
                    self.wgc = None;
                }
                // Tier-2 background fallback: PrintWindow(PW_RENDERFULLCONTENT) if occluded
                if !win.is_foreground && win.window_rect.width > 0 && win.window_rect.height > 0 {
                    let need_new = match self.gdi {
                        Some(ref g) => {
                            g.width != win.window_rect.width || g.height != win.window_rect.height
                        }
                        None => true,
                    };
                    if need_new {
                        self.gdi = Some(GdiReusableSurface::new(
                            win.window_rect.width,
                            win.window_rect.height,
                        )?);
                    }
                    if let Ok(full_win) = self.gdi.as_ref().unwrap().grab_window_print(win.hwnd) {
                        let (cx, cy) = win.client_offset_in_window();
                        let cx_u = cx.max(0) as u32;
                        let cy_u = cy.max(0) as u32;
                        if let Some(r) = region {
                            if r.x >= 0 && r.y >= 0 {
                                let lx = cx_u + (r.x as u32);
                                let ly = cy_u + (r.y as u32);
                                if let Some(cropped) = full_win.crop(lx, ly, r.width, r.height) {
                                    return Ok(cropped);
                                }
                            }
                        } else if win.client_rect.width > 0 && win.client_rect.height > 0 {
                            if let Some(cropped) = full_win.crop(
                                cx_u,
                                cy_u,
                                win.client_rect.width,
                                win.client_rect.height,
                            ) {
                                return Ok(cropped);
                            }
                        } else {
                            return Ok(full_win);
                        }
                    }
                }
                // Tier-3 GDI BitBlt fallback when tracking a window: convert window-client ROI to screen coords.
                if let Some(r) = region {
                    let screen_r = Region {
                        x: win.client_rect.x + r.x,
                        y: win.client_rect.y + r.y,
                        width: r.width,
                        height: r.height,
                    };
                    return self.grab_via_gdi(Some(screen_r));
                } else if win.client_rect.width > 0 && win.client_rect.height > 0 {
                    return self.grab_via_gdi(Some(win.client_rect));
                }
            }
        }
        self.grab_via_gdi(region)
    }

    fn request_foreground(&mut self) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{
            SetForegroundWindow, ShowWindowAsync, SW_RESTORE,
        };
        let Some(window) = self.resolve_window() else {
            return false;
        };
        if !is_wow_process(window.hwnd) {
            return false;
        }
        unsafe {
            if window.is_minimized {
                let _ = ShowWindowAsync(window.hwnd, SW_RESTORE);
            }
            GetForegroundWindow() == window.hwnd || SetForegroundWindow(window.hwnd).as_bool()
        }
    }

    fn window_info(&mut self) -> WbResult<Option<WindowInfo>> {
        Ok(self.resolve_window().map(|w| WindowInfo {
            title: w.title,
            client_rect: w.client_rect,
            is_foreground: w.is_foreground,
        }))
    }

    fn screen_size(&mut self) -> WbResult<(u32, u32)> {
        if !self.window_title.is_empty() {
            if let Some(win) = self.resolve_window() {
                if win.client_rect.width > 0 && win.client_rect.height > 0 {
                    return Ok((win.client_rect.width, win.client_rect.height));
                }
            }
        }
        unsafe {
            let w = GetSystemMetrics(SM_CXSCREEN).max(1) as u32;
            let h = GetSystemMetrics(SM_CYSCREEN).max(1) as u32;
            Ok((w, h))
        }
    }
}
