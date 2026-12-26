// SPDX-License-Identifier: GPL-3.0-or-later
//! Windows Graphics Capture of one monitor, cursor included.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

use geserdesk_proto::Size;
use windows::core::Interface;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11DeviceContext, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use super::device::Device;
use super::Doing;
use crate::VideoError;

pub struct Capture {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    context: ID3D11DeviceContext,
    arrived: Receiver<()>,
    closed: Arc<AtomicBool>,
    size: Size,
    /// Our copy of the newest picture: the pool's own must be given back at once, or
    /// Windows stops delivering and the last change on the screen is never seen.
    latest: ID3D11Texture2D,
    has_picture: bool,
    fresh: bool,
}

impl Capture {
    pub fn start(device: &Device, monitor: HMONITOR) -> Result<Self, VideoError> {
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .doing("finding Windows Graphics Capture")?;
        // SAFETY: `monitor` came from the enumeration just now; a stale one is an error.
        let item: GraphicsCaptureItem =
            unsafe { interop.CreateForMonitor(monitor) }.doing("capturing the monitor")?;
        let at = item.Size().doing("reading the monitor's size")?;

        let dxgi: IDXGIDevice = device.d3d.cast().doing("reading the graphics device")?;
        // SAFETY: a live device.
        let winrt: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .and_then(|d| d.cast())
            .doing("sharing the graphics device")?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            at,
        )
        .doing("making the capture buffers")?;

        // One waiting signal is enough: `wait` takes every picture there is.
        let (tx, arrived) = sync_channel(1);
        let signal = tx.clone();
        pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            let _ = signal.try_send(());
            Ok(())
        }))
        .doing("watching for pictures")?;
        let closed = Arc::new(AtomicBool::new(false));
        let gone = Arc::clone(&closed);
        item.Closed(&TypedEventHandler::new(move |_, _| {
            gone.store(true, Ordering::Relaxed);
            let _ = tx.try_send(());
            Ok(())
        }))
        .doing("watching the monitor")?;

        let session = pool
            .CreateCaptureSession(&item)
            .doing("starting the capture")?;
        // Older Windows 11 builds may not have the switch; the border is only a nuisance.
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIsCursorCaptureEnabled(true);
        session.StartCapture().doing("starting the capture")?;

        let size = Size {
            w: at.Width,
            h: at.Height,
        };
        let latest = device.texture(
            (at.Width as u32, at.Height as u32),
            DXGI_FORMAT_B8G8R8A8_UNORM,
            D3D11_USAGE_DEFAULT,
            D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE,
            Default::default(),
        )?;
        Ok(Self {
            session,
            pool,
            context: device.context.clone(),
            arrived,
            closed,
            size,
            latest,
            has_picture: false,
            fresh: false,
        })
    }

    pub const fn size(&self) -> Size {
        self.size
    }

    pub fn wait(&mut self, timeout: Duration) -> Result<bool, VideoError> {
        // A picture nobody took yet does not have to wait for another.
        let signalled = if self.fresh {
            match self.arrived.try_recv() {
                Ok(()) => true,
                Err(TryRecvError::Empty) => false,
                Err(TryRecvError::Disconnected) => return Err(VideoError::Lost),
            }
        } else {
            match self.arrived.recv_timeout(timeout) {
                Ok(()) => true,
                Err(RecvTimeoutError::Timeout) => false,
                Err(RecvTimeoutError::Disconnected) => return Err(VideoError::Lost),
            }
        };
        if self.closed.load(Ordering::Relaxed) {
            return Err(VideoError::Lost);
        }
        if signalled {
            self.take_all()?;
        }
        Ok(self.fresh)
    }

    /// Copy the newest picture out and give every buffer back.
    fn take_all(&mut self) -> Result<(), VideoError> {
        let mut newest = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            if let Some(old) = newest.replace(frame) {
                let _ = old.Close();
            }
        }
        let Some(frame) = newest else { return Ok(()) };
        let now = frame.ContentSize().doing("reading a picture")?;
        if (now.Width, now.Height) != (self.size.w, self.size.h) {
            return Err(VideoError::Lost); // another resolution: start over
        }
        let access: IDirect3DDxgiInterfaceAccess = frame
            .Surface()
            .and_then(|s| s.cast())
            .doing("reading a picture")?;
        // SAFETY: both textures belong to this device and have the same size and format.
        unsafe {
            let texture: ID3D11Texture2D = access.GetInterface().doing("reading a picture")?;
            self.context.CopyResource(&self.latest, &texture);
        }
        let _ = frame.Close();
        self.has_picture = true;
        self.fresh = true;
        Ok(())
    }

    pub fn latest(&self) -> Option<&ID3D11Texture2D> {
        self.has_picture.then_some(&self.latest)
    }

    pub fn taken(&mut self) {
        self.fresh = false;
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
