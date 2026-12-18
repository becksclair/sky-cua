use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sky_cua_platform::model::{CoordinateSpace, RectF};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{IInspectable, Interface, factory};

use crate::capture_ladder::CapturedFrame;

const WGC_FRAME_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WgcTarget {
    Window(usize),
    Monitor(usize),
}

pub(crate) fn is_supported() -> bool {
    if ensure_mta().is_err() {
        return false;
    }
    GraphicsCaptureSession::IsSupported().unwrap_or(false)
}

pub(crate) fn capture_target(target: WgcTarget) -> Result<CapturedFrame, String> {
    ensure_mta()?;
    let supported = GraphicsCaptureSession::IsSupported()
        .map_err(|error| format!("GraphicsCaptureSession::IsSupported failed: {error}"))?;
    if !supported {
        return Err("Windows.Graphics.Capture is not supported in this session".to_string());
    }

    let (d3d_device, context) = create_d3d11_device()?;
    let dxgi_device: IDXGIDevice = d3d_device
        .cast()
        .map_err(|error| format!("ID3D11Device::cast::<IDXGIDevice> failed: {error}"))?;
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }
        .map_err(|error| format!("CreateDirect3D11DeviceFromDXGIDevice failed: {error}"))?;
    let direct3d_device: IDirect3DDevice = inspectable
        .cast()
        .map_err(|error| format!("IDirect3DDevice cast failed: {error}"))?;
    let direct3d_device = Direct3DDeviceGuard(direct3d_device);

    let item = create_capture_item(target)?;
    let item_size = item
        .Size()
        .map_err(|error| format!("GraphicsCaptureItem::Size failed: {error}"))?;
    if item_size.Width <= 0 || item_size.Height <= 0 {
        return Err(format!(
            "GraphicsCaptureItem reported non-positive dimensions: {}x{}",
            item_size.Width, item_size.Height
        ));
    }

    let wait_state = Arc::new((Mutex::new(WaitState::default()), Condvar::new()));
    let closed_token = {
        let state = Arc::clone(&wait_state);
        let handler = TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
            let (lock, cvar) = &*state;
            if let Ok(mut guard) = lock.lock() {
                guard.closed = true;
                cvar.notify_all();
            }
            Ok(())
        });
        item.Closed(&handler)
            .map_err(|error| format!("GraphicsCaptureItem::Closed registration failed: {error}"))?
    };
    let _closed_guard = ClosedEventGuard {
        item: &item,
        token: closed_token,
    };

    let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &direct3d_device.0,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        1,
        item_size,
    )
    .map_err(|error| format!("Direct3D11CaptureFramePool::CreateFreeThreaded failed: {error}"))?;
    let mut frame_pool = FramePoolGuard {
        pool: frame_pool,
        frame_arrived_token: None,
    };

    {
        let state = Arc::clone(&wait_state);
        let handler =
            TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
                let (lock, cvar) = &*state;
                if let Ok(mut guard) = lock.lock() {
                    guard.frame_ready = true;
                    cvar.notify_all();
                }
                Ok(())
            });
        let token = frame_pool
            .pool
            .FrameArrived(&handler)
            .map_err(|error| format!("FrameArrived registration failed: {error}"))?;
        frame_pool.frame_arrived_token = Some(token);
    }

    let session = frame_pool
        .pool
        .CreateCaptureSession(&item)
        .map_err(|error| format!("CreateCaptureSession failed: {error}"))?;
    let session = SessionGuard(session);
    // Match GDI capture (cursor excluded) and suppress the capture border where the OS permits it.
    // Older Windows builds return E_NOINTERFACE or E_ACCESSDENIED; ignore those cleanly.
    let _ = session.0.SetIsCursorCaptureEnabled(false);
    let _ = session.0.SetIsBorderRequired(false);
    session
        .0
        .StartCapture()
        .map_err(|error| format!("GraphicsCaptureSession::StartCapture failed: {error}"))?;

    let frame = wait_for_frame(&frame_pool.pool, &wait_state, WGC_FRAME_TIMEOUT)?;
    let image = read_frame_to_rgb(&d3d_device, &context, &frame.0)?;
    let logical_rect = match target {
        WgcTarget::Window(hwnd) => dwm_extended_frame_bounds(hwnd),
        WgcTarget::Monitor(_) => None,
    };
    Ok(CapturedFrame {
        image,
        logical_rect,
    })
}

/// WGC window capture covers DWM's visible extended frame bounds rather than `GetWindowRect`
/// (which includes invisible Win32 resize borders on Windows 10/11).
fn dwm_extended_frame_bounds(hwnd: usize) -> Option<RectF> {
    let mut rect = RECT::default();
    let ok = unsafe {
        DwmGetWindowAttribute(
            HWND(hwnd as *mut c_void),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast::<c_void>(),
            size_of::<RECT>() as u32,
        )
    };
    if ok.is_err() {
        return None;
    }
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 {
        return None;
    }
    Some(RectF {
        x: f64::from(rect.left),
        y: f64::from(rect.top),
        width: f64::from(width),
        height: f64::from(height),
        space: CoordinateSpace::DesktopLogical,
    })
}

fn create_capture_item(target: WgcTarget) -> Result<GraphicsCaptureItem, String> {
    let interop =
        factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(|error| {
            format!("IGraphicsCaptureItemInterop activation factory failed: {error}")
        })?;
    match target {
        WgcTarget::Window(hwnd) => {
            unsafe { interop.CreateForWindow::<GraphicsCaptureItem>(HWND(hwnd as *mut c_void)) }
                .map_err(|error| format!("CreateForWindow(0x{hwnd:x}) failed: {error}"))
        }
        WgcTarget::Monitor(hmonitor) => unsafe {
            interop.CreateForMonitor::<GraphicsCaptureItem>(HMONITOR(hmonitor as *mut c_void))
        }
        .map_err(|error| format!("CreateForMonitor(0x{hmonitor:x}) failed: {error}")),
    }
}

fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    match try_create_d3d11_device(D3D_DRIVER_TYPE_HARDWARE) {
        Ok(pair) => Ok(pair),
        Err(hw_err) => try_create_d3d11_device(D3D_DRIVER_TYPE_WARP).map_err(|warp_err| {
            format!("D3D11CreateDevice failed (hardware: {hw_err}; warp: {warp_err})")
        }),
    }
}

fn try_create_d3d11_device(
    driver_type: D3D_DRIVER_TYPE,
) -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let feature_levels = [D3D_FEATURE_LEVEL_11_0];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    unsafe {
        D3D11CreateDevice(
            None::<&IDXGIAdapter>,
            driver_type,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|error| error.to_string())?;

    let device = device.ok_or_else(|| "D3D11CreateDevice returned null device".to_string())?;
    let context = context.ok_or_else(|| "D3D11CreateDevice returned null context".to_string())?;
    Ok((device, context))
}

fn wait_for_frame(
    frame_pool: &Direct3D11CaptureFramePool,
    wait_state: &Arc<(Mutex<WaitState>, Condvar)>,
    timeout: Duration,
) -> Result<FrameGuard, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match frame_pool.TryGetNextFrame() {
            Ok(frame) => return Ok(FrameGuard(frame)),
            Err(error) if error.code().is_err() => {
                return Err(format!("TryGetNextFrame failed: {error}"));
            }
            Err(_) => {
                // S_OK with a null frame pointer means no frame is queued yet.
            }
        }

        let (lock, cvar) = &**wait_state;
        let mut guard = lock
            .lock()
            .map_err(|_| "WGC wait mutex poisoned".to_string())?;
        if guard.closed {
            return Err("WGC capture target closed before delivering a frame".to_string());
        }
        if guard.frame_ready {
            guard.frame_ready = false;
            continue;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "WGC timed out after {}ms waiting for a frame",
                timeout.as_millis()
            ));
        }
        let (next_guard, wait_result) = cvar
            .wait_timeout(guard, remaining)
            .map_err(|_| "WGC wait mutex poisoned".to_string())?;
        guard = next_guard;
        if guard.closed {
            return Err("WGC capture target closed before delivering a frame".to_string());
        }
        if guard.frame_ready {
            guard.frame_ready = false;
            continue;
        }
        if wait_result.timed_out() {
            drop(guard);
            if let Ok(frame) = frame_pool.TryGetNextFrame() {
                return Ok(FrameGuard(frame));
            }
            return Err(format!(
                "WGC timed out after {}ms waiting for a frame",
                timeout.as_millis()
            ));
        }
    }
}

fn read_frame_to_rgb(
    d3d_device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    frame: &Direct3D11CaptureFrame,
) -> Result<image::RgbImage, String> {
    let content_size = frame.ContentSize().ok();
    let surface = frame
        .Surface()
        .map_err(|error| format!("Direct3D11CaptureFrame::Surface failed: {error}"))?;
    let access: IDirect3DDxgiInterfaceAccess = surface
        .cast()
        .map_err(|error| format!("IDirect3DDxgiInterfaceAccess cast failed: {error}"))?;
    let texture: ID3D11Texture2D = unsafe { access.GetInterface() }
        .map_err(|error| format!("IDirect3DDxgiInterfaceAccess::GetInterface failed: {error}"))?;

    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    if desc.Width == 0 || desc.Height == 0 {
        return Err(format!(
            "WGC texture has zero dimensions: {}x{}",
            desc.Width, desc.Height
        ));
    }
    if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
        return Err(format!(
            "WGC texture returned unexpected DXGI format: {:?}",
            desc.Format
        ));
    }

    let (copy_width, copy_height) = match content_size {
        Some(size) if size.Width > 0 && size.Height > 0 => (
            (size.Width as u32).min(desc.Width),
            (size.Height as u32).min(desc.Height),
        ),
        _ => (desc.Width, desc.Height),
    };

    let staging_desc = D3D11_TEXTURE2D_DESC {
        Width: desc.Width,
        Height: desc.Height,
        MipLevels: 1,
        ArraySize: 1,
        Format: desc.Format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut staging: Option<ID3D11Texture2D> = None;
    unsafe { d3d_device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }
        .map_err(|error| format!("CreateTexture2D(staging) failed: {error}"))?;
    let staging =
        staging.ok_or_else(|| "CreateTexture2D(staging) returned null texture".to_string())?;

    unsafe { context.CopyResource(&staging, &texture) };

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
        .map_err(|error| format!("ID3D11DeviceContext::Map failed: {error}"))?;
    let _mapped_guard = MappedTextureGuard {
        context,
        texture: &staging,
    };

    if mapped.pData.is_null() {
        return Err("D3D11 staging texture mapped a null pointer".to_string());
    }
    let row_pitch = usize::try_from(mapped.RowPitch)
        .map_err(|_| "D3D11 staging texture RowPitch overflowed usize".to_string())?;
    let row_bytes = (copy_width as usize)
        .checked_mul(4)
        .ok_or_else(|| "WGC row byte width overflowed".to_string())?;
    if row_pitch < row_bytes {
        return Err(format!(
            "D3D11 staging texture RowPitch ({row_pitch}) is smaller than row width ({row_bytes})"
        ));
    }
    let required_bytes = (copy_height as usize - 1)
        .checked_mul(row_pitch)
        .and_then(|offset| offset.checked_add(row_bytes))
        .ok_or_else(|| "WGC mapped buffer byte length overflowed".to_string())?;
    // SAFETY: `Map` succeeded with `D3D11_MAP_READ`, `mapped.pData` is non-null, and D3D11
    // guarantees at least `(Height - 1) * RowPitch + Width * 4` readable bytes for a 2D
    // BGRA8 staging texture; `_mapped_guard` keeps the mapping live for the slice's lifetime.
    let bytes = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), required_bytes) };
    crate::pixels::bgra_strided_to_rgb(bytes, copy_width, copy_height, row_pitch)
        .map_err(|error| error.message)
}

#[derive(Default)]
struct WaitState {
    frame_ready: bool,
    closed: bool,
}

fn ensure_mta() -> Result<(), String> {
    static MTA_PIN: OnceLock<Result<(), String>> = OnceLock::new();
    MTA_PIN
        .get_or_init(|| {
            // Pin the process MTA for the process lifetime so `windows_core::imp::FactoryCache`
            // static WinRT activation factories never outlive MTA teardown.
            unsafe { CoIncrementMTAUsage() }
                .map(|_cookie| ())
                .map_err(|error| format!("CoIncrementMTAUsage failed: {error}"))
        })
        .clone()
}

struct Direct3DDeviceGuard(IDirect3DDevice);

impl Drop for Direct3DDeviceGuard {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

struct ClosedEventGuard<'a> {
    item: &'a GraphicsCaptureItem,
    token: i64,
}

impl Drop for ClosedEventGuard<'_> {
    fn drop(&mut self) {
        let _ = self.item.RemoveClosed(self.token);
    }
}

struct FramePoolGuard {
    pool: Direct3D11CaptureFramePool,
    frame_arrived_token: Option<i64>,
}

impl Drop for FramePoolGuard {
    fn drop(&mut self) {
        if let Some(token) = self.frame_arrived_token.take() {
            let _ = self.pool.RemoveFrameArrived(token);
        }
        let _ = self.pool.Close();
    }
}

struct SessionGuard(GraphicsCaptureSession);

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

struct FrameGuard(Direct3D11CaptureFrame);

impl Drop for FrameGuard {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

struct MappedTextureGuard<'a> {
    context: &'a ID3D11DeviceContext,
    texture: &'a ID3D11Texture2D,
}

impl Drop for MappedTextureGuard<'_> {
    fn drop(&mut self) {
        unsafe { self.context.Unmap(self.texture, 0) };
    }
}
