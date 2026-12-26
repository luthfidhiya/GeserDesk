// SPDX-License-Identifier: GPL-3.0-or-later
//! Which monitors are part of the desktop: what Windows' display settings change with
//! "extend" and "disconnect this display".
//!
//! Joining is not saved in Windows' own memory of monitor arrangements, so a machine
//! that is switched off meanwhile starts without the extra monitor. Taking off is.

use geserdesk_proto::{Point, Size};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_0,
    DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_PIXELFORMAT_32BPP,
    DISPLAYCONFIG_RATIONAL, DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_SOURCE_MODE, DISPLAYCONFIG_TARGET_DEVICE_NAME,
    QDC_ALL_PATHS, QDC_ONLY_ACTIVE_PATHS, QUERY_DISPLAY_CONFIG_FLAGS, SDC_ALLOW_CHANGES, SDC_APPLY,
    SDC_SAVE_TO_DATABASE, SDC_TOPOLOGY_EXTEND, SDC_TOPOLOGY_INTERNAL,
    SDC_USE_SUPPLIED_DISPLAY_CONFIG, SET_DISPLAY_CONFIG_FLAGS,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, POINTL};
use windows::Win32::Graphics::Gdi::{
    DISPLAYCONFIG_PATH_ACTIVE, DISPLAYCONFIG_PATH_MODE_IDX_INVALID as NO_MODE,
};

use crate::VideoError;

fn failed(what: &'static str, code: u32) -> VideoError {
    VideoError::System {
        what,
        detail: format!("Windows answered {code}"),
    }
}

/// The paths (a picture and the monitor it goes to) and the modes they refer to.
type Config = (Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>);

fn query(flags: QUERY_DISPLAY_CONFIG_FLAGS) -> Result<Config, VideoError> {
    // The numbers may grow between the two calls.
    for _ in 0..5 {
        let (mut p, mut m) = (0u32, 0u32);
        // SAFETY: the arrays are as long as Windows is told, and cut to what it filled.
        unsafe {
            let r = GetDisplayConfigBufferSizes(flags, &mut p, &mut m);
            if r != ERROR_SUCCESS {
                return Err(failed("asking about the monitors", r.0));
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); p as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); m as usize];
            let r = QueryDisplayConfig(
                flags,
                &mut p,
                paths.as_mut_ptr(),
                &mut m,
                modes.as_mut_ptr(),
                None,
            );
            if r == ERROR_SUCCESS {
                paths.truncate(p as usize);
                modes.truncate(m as usize);
                return Ok((paths, modes));
            }
            if r != ERROR_INSUFFICIENT_BUFFER {
                return Err(failed("asking about the monitors", r.0));
            }
        }
    }
    Err(failed(
        "asking about the monitors",
        ERROR_INSUFFICIENT_BUFFER.0,
    ))
}

/// The `\\.\DISPLAY7` name of the picture a path starts at.
fn device_of(path: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: path.sourceInfo.adapterId,
            id: path.sourceInfo.id,
        },
        ..Default::default()
    };
    // SAFETY: the header says how large the structure around it is.
    let r = unsafe { DisplayConfigGetDeviceInfo(&mut name.header) };
    let text = &name.viewGdiDeviceName;
    let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
    (r == 0).then(|| String::from_utf16_lossy(&text[..end]))
}

fn set(config: &Config, more: SET_DISPLAY_CONFIG_FLAGS) -> Result<(), VideoError> {
    let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | more;
    // SAFETY: two arrays and their lengths.
    match unsafe { SetDisplayConfig(Some(&config.0), Some(&config.1), flags) } {
        0 => Ok(()),
        code => Err(failed("changing the monitors", code as u32)),
    }
}

/// Whether a path leads to a monitor of the driver, by the maker and model the monitor
/// gives (its EDID). The adapter does not tell: while a monitor duplicates another,
/// Windows lists it as one of the real graphics card's.
fn to_the_driver(path: &DISPLAYCONFIG_PATH_INFO) -> bool {
    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: path.targetInfo.adapterId,
            id: path.targetInfo.id,
        },
        ..Default::default()
    };
    // SAFETY: the header says how large the structure around it is.
    let r = unsafe { DisplayConfigGetDeviceInfo(&mut name.header) };
    r == 0 && is_the_drivers(&String::from_utf16_lossy(&name.monitorDevicePath))
}

fn is_the_drivers(monitor: &str) -> bool {
    monitor.to_ascii_lowercase().contains("#mtt1337#")
}

fn source_of(path: &DISPLAYCONFIG_PATH_INFO) -> (u32, i32, u32) {
    let s = &path.sourceInfo;
    (s.adapterId.LowPart, s.adapterId.HighPart, s.id)
}

/// The driver's monitor that has a part of the desktop to itself, if there is one.
/// One that duplicates another monitor does not count.
pub fn on_the_desktop() -> Result<Option<String>, VideoError> {
    let (paths, _) = query(QDC_ONLY_ACTIVE_PATHS)?;
    Ok(paths
        .iter()
        .filter(|p| to_the_driver(p))
        .find(|p| {
            let same = |q: &&DISPLAYCONFIG_PATH_INFO| source_of(q) == source_of(p);
            paths.iter().filter(same).count() == 1
        })
        .and_then(device_of))
}

/// Make a monitor of the driver part of the desktop, with its corner where `at`
/// says. `mode` chooses the size and the rate for the device it is given. The other monitors stay as
/// they are.
pub fn join(
    at: impl Fn(Size) -> Point,
    mode: impl Fn(&str) -> (Size, u32),
) -> Result<String, VideoError> {
    // Windows likes to let a new monitor duplicate the first one, and offers no other
    // use of it until that ends.
    take_off(None)?;
    let (all, _) = query(QDC_ALL_PATHS)?;
    let (mut new, device) = all
        .into_iter()
        .filter(|p| p.targetInfo.targetAvailable.as_bool() && to_the_driver(p))
        .find_map(|p| device_of(&p).map(|d| (p, d)))
        .ok_or(VideoError::NoMonitor)?;
    let (size, hz) = mode(&device);
    let at = at(size);
    let (mut paths, mut modes) = query(QDC_ONLY_ACTIVE_PATHS)?;

    new.flags |= DISPLAYCONFIG_PATH_ACTIVE;
    new.sourceInfo.Anonymous.modeInfoIdx = modes.len() as u32;
    // The rest of the timing is Windows' to work out. It refuses a rate without the
    // order of the lines.
    new.targetInfo.Anonymous.modeInfoIdx = NO_MODE;
    new.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL {
        Numerator: hz,
        Denominator: 1,
    };
    new.targetInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
    modes.push(DISPLAYCONFIG_MODE_INFO {
        infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
        id: new.sourceInfo.id,
        adapterId: new.sourceInfo.adapterId,
        Anonymous: DISPLAYCONFIG_MODE_INFO_0 {
            sourceMode: DISPLAYCONFIG_SOURCE_MODE {
                width: size.w as u32,
                height: size.h as u32,
                pixelFormat: DISPLAYCONFIG_PIXELFORMAT_32BPP,
                position: POINTL { x: at.x, y: at.y },
            },
        },
    });
    paths.push(new);
    set(&(paths, modes), SET_DISPLAY_CONFIG_FLAGS(0))?;
    Ok(device)
}

/// Take the driver's monitors off, duplicates too, or only the one called `device`.
/// True when there was one to take off.
pub fn take_off(device: Option<&str>) -> Result<bool, VideoError> {
    let (mut paths, mut modes) = query(QDC_ONLY_ACTIVE_PATHS)?;
    let before = paths.len();
    paths.retain(|p| {
        !to_the_driver(p) || device.is_some_and(|d| device_of(p).as_deref() != Some(d))
    });
    if paths.len() == before {
        return Ok(false);
    }
    if paths.is_empty() {
        // The person left only this one on. Any real one is better than none.
        for topology in [SDC_TOPOLOGY_INTERNAL, SDC_TOPOLOGY_EXTEND] {
            // SAFETY: no arrays with a topology.
            if unsafe { SetDisplayConfig(None, None, SDC_APPLY | topology) } == 0 {
                return Ok(true);
            }
        }
        return Err(failed("bringing back a real monitor", 0));
    }
    primary_at_origin(&paths, &mut modes);
    set(&(paths, modes), SDC_SAVE_TO_DATABASE)?;
    Ok(true)
}

/// One monitor must have its corner at the origin (it is the primary one). When that was
/// the one taken off, the first of the others takes its part.
fn primary_at_origin(paths: &[DISPLAYCONFIG_PATH_INFO], modes: &mut [DISPLAYCONFIG_MODE_INFO]) {
    let mut sources: Vec<usize> = paths
        .iter()
        // SAFETY: paths asked for without virtual modes use this side of the union.
        .map(|p| unsafe { p.sourceInfo.Anonymous.modeInfoIdx } as usize)
        .filter(|i| {
            modes
                .get(*i)
                .is_some_and(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
        })
        .collect();
    sources.sort_unstable();
    sources.dedup();
    // SAFETY: these are source modes, checked above.
    let corner = |m: &DISPLAYCONFIG_MODE_INFO| unsafe { m.Anonymous.sourceMode.position };
    if sources
        .iter()
        .any(|i| corner(&modes[*i]) == POINTL { x: 0, y: 0 })
    {
        return;
    }
    let Some(first) = sources.first().map(|i| corner(&modes[*i])) else {
        return;
    };
    for i in sources {
        let at = corner(&modes[i]);
        modes[i].Anonymous.sourceMode.position = POINTL {
            x: at.x - first.x,
            y: at.y - first.y,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(x: i32, y: i32) -> DISPLAYCONFIG_MODE_INFO {
        DISPLAYCONFIG_MODE_INFO {
            infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
            Anonymous: DISPLAYCONFIG_MODE_INFO_0 {
                sourceMode: DISPLAYCONFIG_SOURCE_MODE {
                    position: POINTL { x, y },
                    ..Default::default()
                },
            },
            ..Default::default()
        }
    }

    fn path(mode: u32) -> DISPLAYCONFIG_PATH_INFO {
        let mut p = DISPLAYCONFIG_PATH_INFO::default();
        p.sourceInfo.Anonymous.modeInfoIdx = mode;
        p
    }

    fn corners(modes: &[DISPLAYCONFIG_MODE_INFO]) -> Vec<(i32, i32)> {
        modes
            .iter()
            .map(|m| unsafe { m.Anonymous.sourceMode.position })
            .map(|p| (p.x, p.y))
            .collect()
    }

    #[test]
    fn a_real_monitor_is_never_taken_for_the_drivers() {
        let id = "{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
        assert!(is_the_drivers(&format!(
            r"\\?\DISPLAY#MTT1337#1&28a6823a&0&UID256#{id}"
        )));
        assert!(!is_the_drivers(&format!(
            r"\\?\DISPLAY#LEN9022#4&af73133&0&UID8388688#{id}"
        )));
        assert!(!is_the_drivers(""));
    }

    #[test]
    fn a_desk_without_its_primary_monitor_gets_another() {
        // The one taken off had been made the primary one; the others hang beside it.
        let mut modes = [source(-1920, 100), source(1280, 0)];
        primary_at_origin(&[path(0), path(1)], &mut modes);
        assert_eq!(corners(&modes), [(0, 0), (3200, -100)]);

        let mut modes = [source(1920, 0), source(0, 0)];
        primary_at_origin(&[path(0), path(1)], &mut modes);
        assert_eq!(corners(&modes), [(1920, 0), (0, 0)], "nothing to mend");
    }
}
