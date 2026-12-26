// SPDX-License-Identifier: GPL-3.0-or-later
//! COM, Media Foundation, and the graphics device a monitor hangs on.

use geserdesk_proto::Rect;
use windows::core::{Interface, BOOL};
use windows::Win32::Foundation::{HMODULE, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    D3D11_BIND_FLAG, D3D11_CPU_ACCESS_FLAG, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory1};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_FULL, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

use super::Doing;
use crate::VideoError;

/// COM and Media Foundation, for as long as this thread needs them.
pub struct Runtime {
    /// Both are per thread, so this must not leave it.
    _here: std::marker::PhantomData<*const ()>,
}

impl Runtime {
    pub fn start() -> Result<Self, VideoError> {
        // SAFETY: no preconditions; each success is undone once in `drop`.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .doing("starting COM")?;
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                CoUninitialize();
                return Err(e).doing("starting Media Foundation");
            }
        }
        Ok(Self {
            _here: std::marker::PhantomData,
        })
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: undoes the two successful calls of `start`, on the same thread.
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

/// The monitor that sits exactly at `at` on the desktop.
pub fn monitor_at(at: Rect) -> Option<HMONITOR> {
    struct Search {
        at: Rect,
        found: Option<HMONITOR>,
    }
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the `Search` below, alive for the whole enumeration.
        let search = unsafe { &mut *(data.0 as *mut Search) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is a valid, sized structure.
        if unsafe { GetMonitorInfoW(m, &mut info) }.as_bool() {
            let r = info.rcMonitor;
            if Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top) == search.at {
                search.found = Some(m);
                return false.into();
            }
        }
        true.into()
    }
    let mut search = Search { at, found: None };
    // SAFETY: the callback matches the signature and `search` outlives the call.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&raw mut search as isize));
    }
    search.found
}

pub struct Device {
    pub d3d: ID3D11Device,
    pub context: ID3D11DeviceContext,
}

impl Device {
    /// A device on the GPU that drives `monitor`, or the default one if none says it does.
    pub fn for_monitor(monitor: HMONITOR) -> Result<Self, VideoError> {
        let adapter = adapter_of(monitor);
        let kind = if adapter.is_some() {
            D3D_DRIVER_TYPE_UNKNOWN // the adapter says which
        } else {
            D3D_DRIVER_TYPE_HARDWARE
        };
        let (mut d3d, mut context) = (None, None);
        // SAFETY: the out pointers are valid for the call.
        unsafe {
            D3D11CreateDevice(
                adapter.as_ref(),
                kind,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                Some(&mut context),
            )
            .doing("opening the graphics device")?;
        }
        let (d3d, context): (ID3D11Device, ID3D11DeviceContext) =
            d3d.zip(context).ok_or(VideoError::NoMonitor)?;
        // The encoder uses the device from threads of its own.
        if let Ok(shared) = context.cast::<ID3D11Multithread>() {
            // SAFETY: a plain setter.
            unsafe {
                let _ = shared.SetMultithreadProtected(true);
            }
        }
        Ok(Self { d3d, context })
    }

    pub fn texture(
        &self,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
        usage: D3D11_USAGE,
        bind: D3D11_BIND_FLAG,
        cpu: D3D11_CPU_ACCESS_FLAG,
    ) -> Result<ID3D11Texture2D, VideoError> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: usage,
            BindFlags: bind.0 as u32,
            CPUAccessFlags: cpu.0 as u32,
            MiscFlags: 0,
        };
        let mut texture = None;
        // SAFETY: `desc` is complete and the out pointer valid.
        unsafe { self.d3d.CreateTexture2D(&desc, None, Some(&mut texture)) }
            .doing("making a texture")?;
        texture.ok_or(VideoError::NoMonitor)
    }
}

fn adapter_of(monitor: HMONITOR) -> Option<IDXGIAdapter> {
    // SAFETY: enumeration by index until it says there are no more.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters(a) {
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                if output.GetDesc().is_ok_and(|d| d.Monitor == monitor) {
                    return Some(adapter);
                }
                o += 1;
            }
            a += 1;
        }
    }
    None
}
