// SPDX-License-Identifier: GPL-3.0-or-later
//! The extra monitor that exists only on the other computer.
//!
//! Windows needs a driver to have a monitor with nothing plugged in. This uses the
//! Virtual Display Driver (<https://github.com/VirtualDrivers/Virtual-Display-Driver>),
//! which [`crate::driver`] installs; nothing here configures it or talks to it.
//! Its monitor is only joined to the desktop and taken off it again, the way Windows'
//! own display settings do ("extend" and "disconnect this display").
//!
//! Only a monitor of that driver is ever touched. One that was on the desktop before
//! is used and left there.

use std::path::{Path, PathBuf};

use geserdesk_proto::{Point, Rect, Size};

use crate::VideoError;

/// Whether this machine can have an extra monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    Ready,
    NoDriver,
    Unsupported,
}

/// What is remembered between runs: who put the monitor on the desktop (to take it
/// off if that program died), and where it stood (so it goes back there).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Memory {
    /// The process that has it on the desktop now; 0 for none.
    pid: u32,
    place: Option<Point>,
}

impl Memory {
    fn parse(text: &str) -> Self {
        let mut n = text.split_whitespace();
        let pid = n.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut coordinate = || n.next().and_then(|v| v.parse().ok());
        let place = coordinate()
            .zip(coordinate())
            .map(|(x, y)| Point::new(x, y));
        Self { pid, place }
    }

    fn text(self) -> String {
        match self.place {
            Some(p) => format!("{} {} {}\n", self.pid, p.x, p.y),
            None => format!("{}\n", self.pid),
        }
    }

    fn load(path: &Path) -> Self {
        std::fs::read_to_string(path).map_or_else(|_| Self::default(), |t| Self::parse(&t))
    }

    fn save(self, path: &Path) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(path, self.text()) {
            tracing::warn!(error = %e, "could not remember the extra monitor");
        }
    }
}

/// The best of `modes` for a screen of size `want`: the same size, else the largest
/// that fits in it, else the smallest there is. Of equal sizes the one nearest 60 Hz.
#[cfg_attr(not(windows), allow(dead_code))]
fn best_mode(modes: &[(Size, u32)], want: Size) -> Option<(Size, u32)> {
    let area = |s: Size| i64::from(s.w) * i64::from(s.h);
    let fits = |s: Size| s.w <= want.w && s.h <= want.h;
    modes
        .iter()
        .copied()
        .filter(|(s, _)| s.w >= 640 && s.h >= 480)
        .max_by_key(|&(s, hz)| {
            let size = if fits(s) { area(s) } else { -area(s) };
            (fits(s), size, -(i64::from(hz) - 60).abs())
        })
}

/// Where a new monitor goes when nobody has moved it yet: right of the others, its
/// top level with the primary one's.
#[cfg_attr(not(windows), allow(dead_code))]
fn beside(monitors: &[Rect]) -> Point {
    Point::new(monitors.iter().map(|m| m.x + m.w).max().unwrap_or(0), 0)
}

/// The extra monitor, on the desktop for as long as this lives.
pub struct VirtualDisplay {
    #[cfg_attr(not(windows), allow(dead_code))]
    device: String,
    /// We joined it to the desktop, so we take it off.
    #[cfg_attr(not(windows), allow(dead_code))]
    ours: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    memory: PathBuf,
}

#[cfg(not(windows))]
mod system {
    use super::*;

    pub fn support() -> Support {
        Support::Unsupported
    }

    pub fn attach(_: Size, _: &[Rect], _: &Path) -> Result<VirtualDisplay, VideoError> {
        Err(VideoError::Unsupported)
    }

    pub fn recover(_: &Path) {}

    impl VirtualDisplay {
        pub fn place(&self) -> Option<Rect> {
            None
        }
    }
}

#[cfg(windows)]
mod system {
    #[cfg(target_arch = "x86_64")]
    use std::time::Duration;

    use tracing::{info, warn};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows::Win32::Graphics::Gdi::{
        ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW, CDS_TYPE, DEVMODEW,
        DISPLAY_DEVICEW, DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
        ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };

    use super::*;
    use crate::win::topology;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn text(s: &[u16]) -> String {
        let end = s.iter().position(|c| *c == 0).unwrap_or(s.len());
        String::from_utf16_lossy(&s[..end])
    }

    /// The driver's names for itself: its hardware id, and what device lists show.
    fn is_the_driver(id: &str, name: &str) -> bool {
        id.to_ascii_lowercase().contains("mttvdd")
            || name.eq_ignore_ascii_case("Virtual Display Driver")
    }

    /// Whether Windows lists a display of the driver.
    fn there() -> bool {
        (0..)
            .map_while(|i| {
                let mut d = DISPLAY_DEVICEW {
                    cb: size_of::<DISPLAY_DEVICEW>() as u32,
                    ..Default::default()
                };
                // SAFETY: a sized structure; the loop ends when there are no more.
                unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut d, 0) }
                    .as_bool()
                    .then_some(d)
            })
            .any(|d| is_the_driver(&text(&d.DeviceID), &text(&d.DeviceString)))
    }

    pub fn support() -> Support {
        if there() {
            Support::Ready
        } else {
            Support::NoDriver
        }
    }

    fn empty_mode() -> DEVMODEW {
        DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        }
    }

    fn settings(device: &str, which: ENUM_DISPLAY_SETTINGS_MODE) -> Option<DEVMODEW> {
        let name = wide(device);
        let mut m = empty_mode();
        // SAFETY: a terminated name and a sized structure.
        unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), which, &mut m) }
            .as_bool()
            .then_some(m)
    }

    fn modes(device: &str) -> Vec<(Size, u32)> {
        (0..)
            .map_while(|i| settings(device, ENUM_DISPLAY_SETTINGS_MODE(i)))
            .map(|m| {
                (
                    Size::new(m.dmPelsWidth as i32, m.dmPelsHeight as i32),
                    m.dmDisplayFrequency,
                )
            })
            .collect()
    }

    /// Change a monitor that is on the desktop already.
    fn resize(device: &str, size: Size, hz: u32) -> Result<(), VideoError> {
        let mut mode = empty_mode();
        mode.dmPelsWidth = size.w as u32;
        mode.dmPelsHeight = size.h as u32;
        mode.dmDisplayFrequency = hz;
        mode.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
        let name = wide(device);
        // SAFETY: a terminated name and a complete mode.
        let r = unsafe {
            ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), Some(&mode), None, CDS_TYPE(0), None)
        };
        if r == DISP_CHANGE_SUCCESSFUL {
            return Ok(());
        }
        Err(VideoError::System {
            what: "changing the size of the extra monitor",
            detail: format!("Windows answered {}", r.0),
        })
    }

    fn place_of(device: &str) -> Option<Rect> {
        let m = settings(device, ENUM_CURRENT_SETTINGS)?;
        // SAFETY: display devices use this side of the union.
        let at = unsafe { m.Anonymous1.Anonymous2.dmPosition };
        (m.dmPelsWidth > 0 && m.dmPelsHeight > 0)
            .then(|| Rect::new(at.x, at.y, m.dmPelsWidth as i32, m.dmPelsHeight as i32))
    }

    pub fn attach(
        want: Size,
        monitors: &[Rect],
        memory: &Path,
    ) -> Result<VirtualDisplay, VideoError> {
        if !there() {
            return Err(VideoError::NoDriver);
        }
        let mode =
            |device: &str| best_mode(&modes(device), want).unwrap_or((Size::new(1920, 1080), 60));
        let extra = if let Some(device) = topology::on_the_desktop()? {
            // The person uses it already: it stays when we are done.
            let (size, hz) = mode(&device);
            resize(&device, size, hz)?;
            VirtualDisplay {
                device,
                ours: false,
                memory: memory.to_path_buf(),
            }
        } else {
            let past = Memory::load(memory);
            let at = past.place.unwrap_or_else(|| beside(monitors));
            // Written before the change, so one that half worked is found again.
            Memory {
                pid: std::process::id(),
                ..past
            }
            .save(memory);
            let device = match topology::join(at, mode) {
                Ok(device) => device,
                Err(e) => {
                    if topology::take_off(None).is_ok() {
                        Memory { pid: 0, ..past }.save(memory);
                    }
                    return Err(e);
                }
            };
            VirtualDisplay {
                device,
                ours: true,
                memory: memory.to_path_buf(),
            }
        };
        match extra.place() {
            Some(place) => {
                info!(device = %extra.device, ?place, "the extra monitor is on the desktop")
            }
            None => return Err(VideoError::Lost),
        }
        Ok(extra)
    }

    /// For the installer: wait for the new driver's monitor and take it off the desktop,
    /// where Windows puts it. False when no monitor came.
    #[cfg(target_arch = "x86_64")]
    pub fn settle_off_the_desktop() -> bool {
        const STEP: Duration = Duration::from_millis(500);
        let mut quiet = 0;
        let mut seen = false;
        for _ in 0..40 {
            std::thread::sleep(STEP);
            if !there() {
                quiet = 0;
                continue;
            }
            seen = true;
            match topology::take_off(None) {
                Ok(false) => quiet += 1,
                Ok(true) => quiet = 0,
                Err(e) => {
                    quiet = 0;
                    warn!(error = %e, "could not take off the new monitor");
                }
            }
            // Windows may think again shortly after.
            if quiet >= 8 {
                break;
            }
        }
        seen
    }

    fn alive(pid: u32) -> bool {
        // SAFETY: the handle is closed once.
        unsafe {
            let Ok(p) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
                return false;
            };
            let running = WaitForSingleObject(p, 0) == WAIT_TIMEOUT;
            let _ = CloseHandle(p);
            running
        }
    }

    pub fn recover(memory: &Path) {
        let past = Memory::load(memory);
        if past.pid == 0 || alive(past.pid) {
            return;
        }
        match topology::take_off(None) {
            Ok(true) => info!("took off the extra monitor a session left behind"),
            Ok(false) => {}
            Err(e) => {
                warn!(error = %e, "could not take off the extra monitor");
                return;
            }
        }
        Memory { pid: 0, ..past }.save(memory);
    }

    impl VirtualDisplay {
        /// Where the monitor is on the desktop now; the person may move or resize it.
        pub fn place(&self) -> Option<Rect> {
            place_of(&self.device)
        }
    }

    impl Drop for VirtualDisplay {
        fn drop(&mut self) {
            if !self.ours {
                return;
            }
            let place = self.place().map(|r| Point::new(r.x, r.y));
            match topology::take_off(Some(&self.device)) {
                Ok(_) => {
                    info!("the extra monitor is off the desktop");
                    let past = Memory::load(&self.memory);
                    Memory {
                        pid: 0,
                        place: place.or(past.place),
                    }
                    .save(&self.memory);
                }
                Err(e) => warn!(error = %e, "could not take off the extra monitor"),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_the_driver_is_taken_for_it() {
            assert!(is_the_driver("Root\\MttVDD", "whatever"));
            assert!(is_the_driver("", "Virtual Display Driver"));
            assert!(!is_the_driver(
                "PCI\\VEN_8086&DEV_46A8",
                "Intel(R) Iris(R) Xe Graphics"
            ));
        }
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
pub(crate) use system::settle_off_the_desktop;
pub use system::support;

impl VirtualDisplay {
    /// Put the extra monitor on the desktop, as close to `want` as the driver offers.
    /// `monitors` are the ones there now; `memory` is a file of ours (see [`recover`]).
    pub fn attach(want: Size, monitors: &[Rect], memory: &Path) -> Result<Self, VideoError> {
        system::attach(want, monitors, memory)
    }
}

/// Take off a monitor left on the desktop by a session that died. Does nothing while
/// the one that put it there still runs.
pub fn recover(memory: &Path) {
    system::recover(memory);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_is_the_same_size_or_the_largest_that_fits() {
        let s = Size::new;
        let modes = [
            (s(800, 600), 60),
            (s(1366, 768), 60),
            (s(1920, 1080), 30),
            (s(1920, 1080), 60),
            (s(1920, 1080), 144),
            (s(2560, 1440), 60),
        ];
        let best = |w, h| best_mode(&modes, s(w, h));
        assert_eq!(best(1920, 1080), Some((s(1920, 1080), 60)));
        assert_eq!(best(1920, 1200), Some((s(1920, 1080), 60)));
        assert_eq!(best(1600, 900), Some((s(1366, 768), 60)));
        assert_eq!(
            best(640, 480),
            Some((s(800, 600), 60)),
            "none fits: the smallest"
        );
        assert_eq!(best_mode(&[], s(1920, 1080)), None);
    }

    #[test]
    fn a_new_monitor_goes_right_of_the_others() {
        let desk = [
            Rect::new(0, 0, 1920, 1080),
            Rect::new(1920, -200, 2560, 1440),
        ];
        assert_eq!(beside(&desk), Point::new(4480, 0));
        assert_eq!(beside(&[]), Point::new(0, 0));
    }

    #[test]
    fn the_memory_survives_a_round_trip_and_nonsense() {
        for m in [
            Memory::default(),
            Memory {
                pid: 42,
                place: Some(Point::new(-1920, 30)),
            },
        ] {
            assert_eq!(Memory::parse(&m.text()), m);
        }
        assert_eq!(Memory::parse("what 1"), Memory::default());
    }
}
