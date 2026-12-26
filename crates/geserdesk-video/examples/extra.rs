// SPDX-License-Identifier: GPL-3.0-or-later
//! Try the extra monitor on this machine: joined to the desktop for a few seconds and
//! taken off again. Needs the driver (the app installs it).
//!
//! `cargo run -p geserdesk-video --example extra -- [width height]`

use std::time::{Duration, Instant};

use geserdesk_proto::Size;
use geserdesk_video::virtual_display::{support, VirtualDisplay};

fn main() {
    tracing_subscriber::fmt().with_env_filter("debug").init();
    geserdesk_platform::init_process();
    let n: Vec<i32> = std::env::args().skip(1).flat_map(|a| a.parse()).collect();
    let want = match n[..] {
        [w, h, ..] => Size::new(w, h),
        _ => Size::new(1920, 1080),
    };
    let monitors = || geserdesk_platform::monitors().unwrap_or_default();
    println!("driver: {:?}\nbefore: {:?}", support(), monitors());

    let memory = std::env::temp_dir().join("geserdesk-extra-example");
    let _ = std::fs::remove_file(&memory);
    let began = Instant::now();
    match VirtualDisplay::attach(want, &monitors(), &memory) {
        Ok(extra) => {
            println!("joined in {:?} at {:?}", began.elapsed(), extra.place());
            std::thread::sleep(Duration::from_secs(4));
            println!("during: {:?}", monitors());
        }
        Err(e) => println!("not joined: {e}"),
    }
    std::thread::sleep(Duration::from_secs(1));
    println!("after: {:?}", monitors());
}
