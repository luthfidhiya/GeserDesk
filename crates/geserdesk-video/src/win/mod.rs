// SPDX-License-Identifier: GPL-3.0-or-later
//! The Windows source: capture, convert and encode on one GPU, so a picture never
//! crosses to the CPU before it is H.264.

mod capture;
mod convert;
mod device;
mod encoder;
pub(crate) mod topology;

use std::time::Duration;

use geserdesk_proto::Size;
use tracing::{info, warn};

use self::capture::Capture;
use self::convert::Converter;
use self::device::{Device, Runtime};
use self::encoder::Encoder;
use crate::{fit, Encoded, Settings, VideoError, VideoSource};

/// Name the call that failed.
trait Doing<T> {
    fn doing(self, what: &'static str) -> Result<T, VideoError>;
}

impl<T> Doing<T> for windows::core::Result<T> {
    fn doing(self, what: &'static str) -> Result<T, VideoError> {
        self.map_err(|e| VideoError::System {
            what,
            detail: e.to_string(),
        })
    }
}

/// Fields drop in order: everything made from the device and the runtime goes first.
pub struct Source {
    capture: Capture,
    converter: Converter,
    encoder: Encoder,
    device: Device,
    settings: Settings,
    size: Size,
    /// Pictures encoded so far, to tell an encoder that fails from the start.
    encoded: u64,
    _runtime: Runtime,
}

impl Source {
    pub fn open(settings: Settings) -> Result<Self, VideoError> {
        let runtime = Runtime::start()?;
        let monitor = device::monitor_at(settings.monitor).ok_or(VideoError::NoMonitor)?;
        let device = Device::for_monitor(monitor)?;
        let capture = Capture::start(&device, monitor)?;
        let size = fit(capture.size(), settings.max);
        let converter = Converter::new(&device, capture.size(), size, settings.fps)?;
        let encoder = Encoder::best(&device, size, settings.bits_per_second, settings.fps)?;
        info!(
            encoder = encoder.name(),
            width = size.w,
            height = size.h,
            "sharing a monitor"
        );
        Ok(Self {
            capture,
            converter,
            encoder,
            device,
            settings,
            size,
            encoded: 0,
            _runtime: runtime,
        })
    }
}

impl VideoSource for Source {
    fn size(&self) -> Size {
        self.size
    }

    fn wait(&mut self, timeout: Duration) -> Result<bool, VideoError> {
        self.capture.wait(timeout)
    }

    fn encode(&mut self) -> Result<Option<Encoded>, VideoError> {
        let Some(picture) = self.capture.latest() else {
            return Ok(None);
        };
        let nv12 = self.converter.convert(picture)?;
        let result = self.encoder.encode(&self.device, nv12);
        let result = match result {
            // A GPU encoder that accepts its settings and then fails on the first
            // picture: Microsoft's own does the job instead.
            Err(e) if self.encoded == 0 && self.encoder.on_gpu() => {
                warn!(error = %e, encoder = self.encoder.name(), "falling back to the software encoder");
                self.encoder = Encoder::software(
                    &self.device,
                    self.size,
                    self.settings.bits_per_second,
                    self.settings.fps,
                )?;
                self.encoder.encode(&self.device, nv12)
            }
            other => other,
        };
        if matches!(result, Ok(Some(_))) {
            self.encoded += 1;
        }
        self.capture.taken();
        result
    }

    fn request_key(&mut self) {
        self.encoder.request_key();
    }

    fn set_bitrate(&mut self, bits_per_second: u32) {
        self.settings.bits_per_second = bits_per_second;
        self.encoder.set_bitrate(bits_per_second);
    }
}
