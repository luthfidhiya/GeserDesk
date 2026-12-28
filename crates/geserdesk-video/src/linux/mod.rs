// SPDX-License-Identifier: GPL-3.0-or-later
//! The Linux source: X11 pictures through shared memory, H.264 by GStreamer.

mod capture;
mod convert;
mod encoder;
mod quality;

use std::time::Duration;

use geserdesk_proto::Size;
use tracing::info;

use self::capture::Capture;
use self::encoder::Encoder;
use crate::{fit, Encoded, Settings, VideoError, VideoSource};

/// Name the call that failed.
trait Doing<T> {
    fn doing(self, what: &'static str) -> Result<T, VideoError>;
}

impl<T, E: std::fmt::Display> Doing<T> for Result<T, E> {
    fn doing(self, what: &'static str) -> Result<T, VideoError> {
        self.map_err(|e| VideoError::System {
            what,
            detail: e.to_string(),
        })
    }
}

pub struct Source {
    capture: Capture,
    encoder: Encoder,
    size: Size,
}

impl Source {
    pub fn open(settings: Settings) -> Result<Self, VideoError> {
        let capture = Capture::start(settings.monitor)?;
        let from = Size::new(settings.monitor.w, settings.monitor.h);
        let size = fit(from, settings.max);
        let encoder = Encoder::best(from, size, settings.bits_per_second, settings.fps)?;
        info!(
            encoder = encoder.name(),
            width = size.w,
            height = size.h,
            "sharing a monitor"
        );
        Ok(Self {
            capture,
            encoder,
            size,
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
        let picture = self.capture.picture()?;
        self.encoder.encode(picture)
    }

    fn request_key(&mut self) {
        self.encoder.request_key();
    }

    fn set_bitrate(&mut self, bits_per_second: u32) {
        self.encoder.set_bitrate(bits_per_second);
    }
}
