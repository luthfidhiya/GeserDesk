// SPDX-License-Identifier: GPL-3.0-or-later
//! One monitor of the X11 desktop, with the pointer drawn on it.
//!
//! The X server copies the picture into memory shared with it, and DAMAGE tells when
//! there is something new to copy, so a still screen costs next to nothing.

use std::time::{Duration, Instant};

use geserdesk_proto::Rect;
use memmap2::MmapMut;
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{ftruncate, memfd_create, MemfdFlags};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::xfixes::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat, ImageOrder, Window};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::NONE;

use super::Doing;
use crate::VideoError;

const WHAT: &str = "capturing the screen";
/// Moving the pointer is no damage, so its place is asked for this often.
const POINTER_POLL: Duration = Duration::from_millis(15);

/// What the pointer looks like: premultiplied ARGB, and the pixel it points with.
struct Pointer {
    pixels: Vec<u32>,
    w: i32,
    h: i32,
    hot: (i32, i32),
}

pub struct Capture {
    conn: RustConnection,
    root: Window,
    monitor: Rect,
    shared: MmapMut,
    segment: shm::Seg,
    damage: damage::Damage,
    /// Where the damage is put, to see whether it is on this monitor.
    region: xfixes::Region,
    pointer: Option<Pointer>,
    /// Where the pointer was, on the desktop.
    at: (i32, i32),
    /// Something changed since the last picture.
    fresh: bool,
}

impl Capture {
    pub fn start(monitor: Rect) -> Result<Self, VideoError> {
        let (conn, screen) = x11rb::connect(None).doing(WHAT)?;
        let setup = conn.setup();
        let screen = &setup.roots[screen];
        let root = screen.root;
        let depth = screen.root_depth;
        let bits = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == depth)
            .map(|f| f.bits_per_pixel);
        if depth != 24 || bits != Some(32) || setup.image_byte_order != ImageOrder::LSB_FIRST {
            return Err(VideoError::System {
                what: WHAT,
                detail: format!("a screen of {depth} bits a pixel is not supported"),
            });
        }
        let desktop = conn.get_geometry(root).doing(WHAT)?.reply().doing(WHAT)?;
        let desktop = Rect::new(0, 0, desktop.width.into(), desktop.height.into());
        // The X server refuses a picture that reaches outside.
        if monitor.w <= 0
            || monitor.h <= 0
            || monitor.x < 0
            || monitor.y < 0
            || monitor.right() > desktop.right()
            || monitor.bottom() > desktop.bottom()
        {
            return Err(VideoError::NoMonitor);
        }

        for name in [
            damage::X11_EXTENSION_NAME,
            shm::X11_EXTENSION_NAME,
            xfixes::X11_EXTENSION_NAME,
            randr::X11_EXTENSION_NAME,
        ] {
            if conn.extension_information(name).doing(WHAT)?.is_none() {
                return Err(VideoError::System {
                    what: WHAT,
                    detail: format!("the X server has no {name} extension"),
                });
            }
        }
        // The server answers requests of these two only after being asked their version.
        let _ = conn
            .xfixes_query_version(5, 0)
            .doing(WHAT)?
            .reply()
            .doing(WHAT)?;
        let _ = conn
            .damage_query_version(1, 1)
            .doing(WHAT)?
            .reply()
            .doing(WHAT)?;

        let bytes = monitor.w as usize * monitor.h as usize * 4;
        let file = memfd_create("geserdesk-screen", MemfdFlags::CLOEXEC).doing(WHAT)?;
        ftruncate(&file, bytes as u64).doing(WHAT)?;
        // SAFETY: the memory file is this capture's own. Only the X server writes to it
        // besides us, and only while it answers `shm_get_image`, which is waited for.
        let shared = unsafe { MmapMut::map_mut(&file) }.doing(WHAT)?;
        let segment = conn.generate_id().doing(WHAT)?;
        conn.shm_attach_fd(segment, file, false)
            .doing(WHAT)?
            .check()
            .doing(WHAT)?;

        let region = conn.generate_id().doing(WHAT)?;
        conn.xfixes_create_region(region, &[]).doing(WHAT)?;
        let damage = conn.generate_id().doing(WHAT)?;
        conn.damage_create(damage, root, damage::ReportLevel::NON_EMPTY)
            .doing(WHAT)?
            .check()
            .doing(WHAT)?;
        conn.xfixes_select_cursor_input(root, xfixes::CursorNotifyMask::DISPLAY_CURSOR)
            .doing(WHAT)?;
        conn.randr_select_input(
            root,
            randr::NotifyMask::SCREEN_CHANGE | randr::NotifyMask::CRTC_CHANGE,
        )
        .doing(WHAT)?;

        let mut capture = Self {
            conn,
            root,
            monitor,
            shared,
            segment,
            damage,
            region,
            pointer: None,
            at: (0, 0),
            fresh: true,
        };
        capture.pointer = capture.look_of_pointer()?;
        capture.at = capture.place_of_pointer()?;
        Ok(capture)
    }

    /// Wait up to `timeout` for a change; true when there is one since the last picture.
    pub fn wait(&mut self, timeout: Duration) -> Result<bool, VideoError> {
        let end = Instant::now() + timeout;
        loop {
            self.look()?;
            let left = end.saturating_duration_since(Instant::now());
            if self.fresh || left.is_zero() {
                return Ok(self.fresh);
            }
            let nap = left.min(POINTER_POLL);
            let nap = Timespec {
                tv_sec: 0,
                tv_nsec: nap.as_nanos() as _,
            };
            let mut fds = [PollFd::new(self.conn.stream(), PollFlags::IN)];
            match poll(&mut fds, Some(&nap)) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(e).doing(WHAT),
            }
        }
    }

    /// Take in what the X server has told, and where the pointer is.
    fn look(&mut self) -> Result<(), VideoError> {
        let mut damaged = false;
        let mut reshaped = false;
        while let Some(event) = self.conn.poll_for_event().doing(WHAT)? {
            match event {
                Event::DamageNotify(_) => damaged = true,
                Event::XfixesCursorNotify(_) => reshaped = true,
                Event::RandrScreenChangeNotify(_) | Event::RandrNotify(_) => {
                    return Err(VideoError::Lost)
                }
                _ => {}
            }
        }
        if damaged {
            // Taken off before the picture is copied: what comes later is told again.
            self.conn
                .damage_subtract(self.damage, NONE, self.region)
                .doing(WHAT)?;
            let r = self
                .conn
                .xfixes_fetch_region(self.region)
                .doing(WHAT)?
                .reply()
                .doing(WHAT)?
                .extents;
            let r = Rect::new(r.x.into(), r.y.into(), r.width.into(), r.height.into());
            self.fresh |= touches(r, self.monitor);
        }
        let was_here = self.pointer_is_here();
        if reshaped {
            self.pointer = self.look_of_pointer()?;
            self.fresh |= was_here;
        }
        let at = self.place_of_pointer()?;
        if at != self.at {
            self.at = at;
            self.fresh |= was_here || self.pointer_is_here();
        }
        Ok(())
    }

    /// The monitor as it is now: rows of blue, green, red and an unused byte.
    pub fn picture(&mut self) -> Result<&[u8], VideoError> {
        self.fresh = false;
        let m = self.monitor;
        self.conn
            .shm_get_image(
                self.root,
                m.x as i16,
                m.y as i16,
                m.w as u16,
                m.h as u16,
                !0,
                ImageFormat::Z_PIXMAP.into(),
                self.segment,
                0,
            )
            .doing(WHAT)?
            .reply()
            // The desktop shrank under it; the event that says so is on its way.
            .map_err(|_| VideoError::Lost)?;
        if let Some(p) = &self.pointer {
            let corner = (self.at.0 - p.hot.0 - m.x, self.at.1 - p.hot.1 - m.y);
            draw(&mut self.shared, (m.w, m.h), p, corner);
        }
        Ok(&self.shared)
    }

    fn pointer_is_here(&self) -> bool {
        self.pointer.as_ref().is_some_and(|p| {
            let corner = (self.at.0 - p.hot.0, self.at.1 - p.hot.1);
            touches(Rect::new(corner.0, corner.1, p.w, p.h), self.monitor)
        })
    }

    fn place_of_pointer(&self) -> Result<(i32, i32), VideoError> {
        let p = self
            .conn
            .query_pointer(self.root)
            .doing(WHAT)?
            .reply()
            .doing(WHAT)?;
        Ok((p.root_x.into(), p.root_y.into()))
    }

    /// `None` when there is no pointer to see.
    fn look_of_pointer(&self) -> Result<Option<Pointer>, VideoError> {
        let Ok(c) = self.conn.xfixes_get_cursor_image().doing(WHAT)?.reply() else {
            return Ok(None);
        };
        Ok(Some(Pointer {
            w: c.width.into(),
            h: c.height.into(),
            hot: (c.xhot.into(), c.yhot.into()),
            pixels: c.cursor_image,
        }))
    }
}

fn touches(a: Rect, b: Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

/// Lay the pointer over a picture of `size`, its corner at `corner`, which may be outside.
fn draw(picture: &mut [u8], size: (i32, i32), p: &Pointer, corner: (i32, i32)) {
    for y in 0..p.h {
        let to_y = corner.1 + y;
        if !(0..size.1).contains(&to_y) {
            continue;
        }
        for x in 0..p.w {
            let to_x = corner.0 + x;
            if !(0..size.0).contains(&to_x) {
                continue;
            }
            let Some(&argb) = p.pixels.get((y * p.w + x) as usize) else {
                return;
            };
            let [b, g, r, a] = argb.to_le_bytes();
            if a == 0 {
                continue;
            }
            let at = (to_y as usize * size.0 as usize + to_x as usize) * 4;
            for (under, over) in picture[at..at + 3].iter_mut().zip([b, g, r]) {
                let kept = u32::from(*under) * (255 - u32::from(a)) / 255;
                *under = (u32::from(over) + kept).min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pointer(pixels: Vec<u32>, w: i32, h: i32) -> Pointer {
        Pointer {
            pixels,
            w,
            h,
            hot: (0, 0),
        }
    }

    #[test]
    fn the_pointer_is_laid_over_the_picture() {
        // One solid red pixel, one half black, one that is not there.
        let p = pointer(vec![0xffff_0000, 0x8000_0000, 0], 3, 1);
        let mut picture = [200u8, 200, 200, 7].repeat(3);
        draw(&mut picture, (3, 1), &p, (0, 0));
        assert_eq!(picture, [0, 0, 255, 7, 99, 99, 99, 7, 200, 200, 200, 7]);
    }

    #[test]
    fn a_pointer_over_the_edge_is_cut_off() {
        let p = pointer(vec![0xffff_ffff; 4], 2, 2);
        for (corner, white) in [((-1, -1), 0), ((1, 1), 3)] {
            let mut picture = vec![0u8; 16];
            draw(&mut picture, (2, 2), &p, corner);
            let lit: Vec<usize> = (0..4).filter(|i| picture[i * 4] == 255).collect();
            assert_eq!(lit, [white]);
        }
        let mut picture = vec![0u8; 16];
        draw(&mut picture, (2, 2), &p, (5, -9));
        assert_eq!(picture, [0; 16]);
    }

    #[test]
    fn only_what_is_on_the_monitor_counts() {
        let second = Rect::new(1920, 0, 1280, 1024);
        assert!(touches(Rect::new(1900, 10, 21, 5), second));
        assert!(!touches(Rect::new(1900, 10, 20, 5), second));
        assert!(!touches(Rect::new(1920, 1024, 9, 9), second));
    }
}
