// SPDX-License-Identifier: GPL-3.0-or-later
//! Screen capture and H.264 encoding for the wireless monitor.
//!
//! A [`VideoSource`] watches one monitor and turns its newest picture into H.264.
//! It is made, used and dropped on one thread (the graphics objects belong to it);
//! the server's video session runs that thread and decides when a picture is worth
//! encoding. Nothing here knows about the network.
//!
//! On Windows: Windows Graphics Capture, the GPU's video processor for scaling and
//! colour, and Media Foundation for the encoder. On Linux: X11 (shared memory, and the
//! DAMAGE extension to know when something changed) and GStreamer. Elsewhere [`open`]
//! says there is none.

use std::time::Duration;

use geserdesk_proto::{Rect, Size};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod win;

pub mod driver;
pub mod virtual_display;

/// Why there is no picture.
#[derive(Debug, thiserror::Error)]
pub enum VideoError {
    #[error("sharing the screen is not supported on this system yet")]
    Unsupported,
    #[error("the virtual display driver is not installed")]
    NoDriver,
    #[error("no such monitor")]
    NoMonitor,
    #[cfg_attr(
        windows,
        error("no H.264 encoder works here (Windows N editions need the Media Feature Pack)")
    )]
    #[cfg_attr(
        not(windows),
        error("no H.264 encoder works here (install gstreamer1.0-plugins-ugly)")
    )]
    NoEncoder,
    /// The monitor went away or changed; open it again.
    #[error("the captured monitor is gone")]
    Lost,
    #[error("{what}: {detail}")]
    System { what: &'static str, detail: String },
}

/// One encoded picture: H.264 Annex B, with the parameter sets before a key frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoded {
    /// Decoding can start here.
    pub key: bool,
    pub data: Vec<u8>,
}

/// A monitor being captured and encoded.
pub trait VideoSource {
    /// The size of the encoded picture.
    fn size(&self) -> Size;

    /// Wait up to `timeout` for the screen to change. True when there is a picture
    /// newer than the last one encoded. Older ones it skipped are gone, so what is
    /// encoded next is always what the screen shows now.
    fn wait(&mut self, timeout: Duration) -> Result<bool, VideoError>;

    /// Encode the newest picture, changed or not. `None` when the encoder keeps it
    /// for now, or nothing was captured yet.
    fn encode(&mut self) -> Result<Option<Encoded>, VideoError>;

    /// Make the next picture a key frame.
    fn request_key(&mut self);

    /// Aim for this many bits per second from now on.
    fn set_bitrate(&mut self, bits_per_second: u32);
}

/// What to capture and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// The monitor, by its place on the desktop (as `geserdesk_platform::monitors` lists it).
    pub monitor: Rect,
    /// The largest picture the other side can use; a larger monitor is scaled down.
    pub max: Size,
    pub bits_per_second: u32,
    pub fps: u32,
}

/// Start capturing. Call it on the thread that will use the source.
#[cfg(windows)]
pub fn open(settings: Settings) -> Result<Box<dyn VideoSource>, VideoError> {
    Ok(Box::new(win::Source::open(settings)?))
}

/// Start capturing. Call it on the thread that will use the source.
#[cfg(target_os = "linux")]
pub fn open(settings: Settings) -> Result<Box<dyn VideoSource>, VideoError> {
    Ok(Box::new(linux::Source::open(settings)?))
}

/// Start capturing. Call it on the thread that will use the source.
#[cfg(not(any(windows, target_os = "linux")))]
pub fn open(_settings: Settings) -> Result<Box<dyn VideoSource>, VideoError> {
    Err(VideoError::Unsupported)
}

/// Whether [`open`] can work on this system at all.
pub const fn supported() -> bool {
    cfg!(any(windows, target_os = "linux"))
}

/// `from` scaled down to fit `max` with its shape kept, both sides even (H.264 stores
/// colour for blocks of 2x2). Never scaled up: the receiver does that for free.
pub fn fit(from: Size, max: Size) -> Size {
    let (w, h) = (i64::from(from.w.max(2)), i64::from(from.h.max(2)));
    let (mw, mh) = (i64::from(max.w.max(2)), i64::from(max.h.max(2)));
    let (w, h) = if w <= mw && h <= mh {
        (w, h)
    } else if w * mh >= h * mw {
        (mw, h * mw / w)
    } else {
        (w * mh / h, mh)
    };
    let even = |v: i64| ((v.max(2)) & !1) as i32;
    Size {
        w: even(w),
        h: even(h),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(w: i32, h: i32) -> Size {
        Size { w, h }
    }

    #[test]
    fn a_picture_is_scaled_down_to_fit_and_never_up() {
        assert_eq!(fit(s(1920, 1080), s(1920, 1080)), s(1920, 1080));
        assert_eq!(fit(s(1920, 1080), s(3840, 2160)), s(1920, 1080));
        assert_eq!(fit(s(3840, 2160), s(1920, 1080)), s(1920, 1080));
        // A taller screen on a wide one, and the other way round.
        assert_eq!(fit(s(1920, 1200), s(1920, 1080)), s(1728, 1080));
        assert_eq!(fit(s(2560, 1080), s(1920, 1080)), s(1920, 810));
    }

    #[test]
    fn both_sides_are_even_and_never_nothing() {
        assert_eq!(fit(s(1367, 769), s(9999, 9999)), s(1366, 768));
        assert_eq!(fit(s(0, 0), s(0, 0)), s(2, 2));
    }
}
