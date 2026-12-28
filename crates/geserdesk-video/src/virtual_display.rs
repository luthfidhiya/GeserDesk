// SPDX-License-Identifier: GPL-3.0-or-later
//! The extra monitor that exists only on the other computer.
//!
//! Windows needs a driver to have a monitor with nothing plugged in. This uses the
//! Virtual Display Driver (<https://github.com/VirtualDrivers/Virtual-Display-Driver>),
//! which [`crate::driver`] installs; nothing here configures it or talks to it.
//! Its monitor is only joined to the desktop and taken off it again, the way Windows'
//! own display settings do ("extend" and "disconnect this display").
//!
//! Only a monitor of that driver is ever touched. To Windows it is always plugged in, so
//! when a real one comes or goes Windows may put it on the desktop with the others: a
//! place for the cursor and for windows that nobody can see. [`take_off_unused`] ends that,
//! if we installed the driver. One that somebody else did may be there on purpose; it is
//! used where it is and left there.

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

/// Note in the file `memory` which process has the monitor on the desktop now (0 for
/// none), so that it can be taken off if that program dies.
#[cfg_attr(not(windows), allow(dead_code))]
fn note_holder(memory: &Path, pid: u32) {
    if let Some(dir) = memory.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(memory, format!("{pid}\n")) {
        tracing::warn!(error = %e, "could not remember the extra monitor");
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn holder(memory: &Path) -> u32 {
    std::fs::read_to_string(memory)
        .ok()
        .and_then(|t| t.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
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

/// How much of its side a monitor must share with its neighbour, at least.
#[cfg_attr(not(windows), allow(dead_code))]
const SHARED_EDGE: i32 = 100;

/// Where a new monitor of `size` goes: against one of the others, as near as it can be
/// to `near` (where the computer it is on stands). Without that, right of them all.
#[cfg_attr(not(windows), allow(dead_code))]
fn beside(monitors: &[Rect], size: Size, near: Option<Rect>) -> Point {
    let right = Point::new(monitors.iter().map(|m| m.x + m.w).max().unwrap_or(0), 0);
    let Some(near) = near else { return right };
    // As `near` has it, but still along the side of the monitor it goes against.
    let along = |want: i32, start: i32, len: i32, own: i32| {
        let shared = SHARED_EDGE.min(len).min(own);
        want.clamp(start - own + shared, start + len - shared)
    };
    let overlaps = |a: &Rect, b: &Rect| {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    };
    let middle = |r: &Rect| (i64::from(2 * r.x + r.w), i64::from(2 * r.y + r.h));
    monitors
        .iter()
        .flat_map(|m| {
            let x = along(near.x, m.x, m.w, size.w);
            let y = along(near.y, m.y, m.h, size.h);
            [
                (m.x + m.w, y),
                (m.x - size.w, y),
                (x, m.y + m.h),
                (x, m.y - size.h),
            ]
        })
        .map(|(x, y)| Rect::new(x, y, size.w, size.h))
        .filter(|r| !monitors.iter().any(|m| overlaps(r, m)))
        .min_by_key(|r| {
            let (a, b) = (middle(r), middle(&near));
            (a.0 - b.0).pow(2) + (a.1 - b.1).pow(2)
        })
        .map_or(right, |r| Point::new(r.x, r.y))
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
    #[cfg(windows)]
    _in_use: system::InUse,
}

#[cfg(not(windows))]
mod system {
    use super::*;

    pub fn support() -> Support {
        Support::Unsupported
    }

    pub fn attach(
        _: Size,
        _: &[Rect],
        _: Option<Rect>,
        _: &Path,
    ) -> Result<VirtualDisplay, VideoError> {
        Err(VideoError::Unsupported)
    }

    pub fn recover(_: &Path) {}

    pub fn take_off_unused() -> bool {
        false
    }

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
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
    use windows::Win32::Graphics::Gdi::{
        ChangeDisplaySettingsExW, EnumDisplayDevicesW, EnumDisplaySettingsW, CDS_TYPE, DEVMODEW,
        DISPLAY_DEVICEW, DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
        ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE,
    };
    use windows::Win32::System::Threading::{
        CreateMutexW, OpenMutexW, OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
        SYNCHRONIZATION_SYNCHRONIZE,
    };

    use super::*;
    use crate::win::topology;

    /// Says to every program of ours in this Windows session, whichever settings folder it
    /// has, that the monitor is being used. Windows ends it with the process.
    pub struct InUse(HANDLE);

    // SAFETY: a handle belongs to the process, not to a thread.
    unsafe impl Send for InUse {}

    const IN_USE: PCWSTR = w!("Local\\GeserDesk extra monitor");

    impl InUse {
        fn start() -> Self {
            // SAFETY: a constant name. Without the handle nobody is told, which is no reason
            // to go without the monitor.
            Self(unsafe { CreateMutexW(None, false, IN_USE) }.unwrap_or_default())
        }

        fn by_anyone() -> bool {
            // SAFETY: a constant name, and the handle is closed once.
            unsafe {
                let there = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, IN_USE);
                there.is_ok_and(|h| CloseHandle(h).is_ok())
            }
        }
    }

    impl Drop for InUse {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: ours, and closed once.
                let _ = unsafe { CloseHandle(self.0) };
            }
        }
    }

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
        near: Option<Rect>,
        memory: &Path,
    ) -> Result<VirtualDisplay, VideoError> {
        if !there() {
            return Err(VideoError::NoDriver);
        }
        let mode =
            |device: &str| best_mode(&modes(device), want).unwrap_or((Size::new(1920, 1080), 60));
        let here = topology::on_the_desktop()?;
        let in_use = InUse::start();
        let extra = if let Some(device) = here.clone().filter(|_| !crate::driver::state().ours) {
            // The person uses it already: it stays when we are done.
            let (size, hz) = mode(&device);
            resize(&device, size, hz)?;
            VirtualDisplay {
                device,
                ours: false,
                memory: memory.to_path_buf(),
                _in_use: in_use,
            }
        } else {
            // Where Windows put it does not matter: it is taken from there first.
            let there = here.and_then(|d| place_of(&d));
            let others: Vec<Rect> = monitors
                .iter()
                .copied()
                .filter(|m| Some(*m) != there)
                .collect();
            let at = |size| beside(&others, size, near);
            // Written before the change, so one that half worked is found again.
            note_holder(memory, std::process::id());
            let device = match topology::join(at, mode) {
                Ok(device) => device,
                Err(e) => {
                    if topology::take_off(None).is_ok() {
                        note_holder(memory, 0);
                    }
                    return Err(e);
                }
            };
            VirtualDisplay {
                device,
                ours: true,
                memory: memory.to_path_buf(),
                _in_use: in_use,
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
        let pid = holder(memory);
        if pid == 0 {
            take_off_unused();
            return;
        }
        if alive(pid) {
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
        note_holder(memory, 0);
    }

    pub fn take_off_unused() -> bool {
        if InUse::by_anyone() || !crate::driver::state().ours {
            return false;
        }
        match topology::take_off(None) {
            Ok(true) => {
                info!("took off the extra monitor: Windows had put it there and nobody uses it");
                true
            }
            Ok(false) => false,
            Err(e) => {
                warn!(error = %e, "could not take off the extra monitor nobody uses");
                false
            }
        }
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
            match topology::take_off(Some(&self.device)) {
                Ok(_) => {
                    info!("the extra monitor is off the desktop");
                    note_holder(&self.memory, 0);
                }
                Err(e) => warn!(error = %e, "could not take off the extra monitor"),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn everyone_knows_of_it_while_it_is_used() {
            // Another program may be using it for real while this runs.
            let before = InUse::by_anyone();
            let ours = InUse::start();
            assert!(InUse::by_anyone());
            drop(ours);
            assert_eq!(InUse::by_anyone(), before);
        }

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
    /// `monitors` are the ones there now, and it goes among them as near as it can to
    /// `near`; `memory` is a file of ours (see [`recover`]).
    pub fn attach(
        want: Size,
        monitors: &[Rect],
        near: Option<Rect>,
        memory: &Path,
    ) -> Result<Self, VideoError> {
        system::attach(want, monitors, near, memory)
    }
}

/// Take the monitor of the driver we installed off the desktop, where Windows put it by
/// itself, unless a client is using it. True when it was there.
pub fn take_off_unused() -> bool {
    system::take_off_unused()
}

/// Take off a monitor left on the desktop by a session that died, or by Windows (see
/// [`take_off_unused`]). Does nothing while the one that put it there still runs.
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
        let size = Size::new(1920, 1080);
        assert_eq!(beside(&desk, size, None), Point::new(4480, 0));
        assert_eq!(beside(&[], size, None), Point::new(0, 0));
    }

    #[test]
    fn a_new_monitor_goes_where_its_computer_stands() {
        let desk = [Rect::new(0, 0, 1920, 1080)];
        let size = Size::new(1920, 1080);
        let at = |x, y| beside(&desk, size, Some(Rect::new(x, y, 1920, 1080)));
        assert_eq!(at(-1920, 0), Point::new(-1920, 0), "exactly there");
        assert_eq!(at(1920, 720), Point::new(1920, 720), "and lower");
        assert_eq!(at(0, -1080), Point::new(0, -1080), "above");
        // Away from the others, or over them: Windows wants it against one.
        assert_eq!(at(-3000, 40), Point::new(-1920, 40));
        assert_eq!(at(1920, 5000), Point::new(1820, 1080));
        assert_eq!(at(300, 0), Point::new(300, 1080));

        // The place left of the second monitor is taken by the first.
        let two = [desk[0], Rect::new(1920, 0, 1920, 1080)];
        let near = Rect::new(1000, 100, 1920, 1080);
        assert_eq!(beside(&two, size, Some(near)), Point::new(1000, 1080));
    }

    #[test]
    fn who_has_the_monitor_is_remembered() {
        let file = std::env::temp_dir().join(format!("geserdesk-holder-{}", std::process::id()));
        assert_eq!(holder(&file), 0, "no file yet");
        note_holder(&file, 42);
        assert_eq!(holder(&file), 42);
        std::fs::write(&file, "7 -1920 30").unwrap(); // as it was written before
        assert_eq!(holder(&file), 7);
        std::fs::write(&file, "what").unwrap();
        assert_eq!(holder(&file), 0);
        let _ = std::fs::remove_file(&file);
    }
}
