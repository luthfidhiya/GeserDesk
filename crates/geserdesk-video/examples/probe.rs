// SPDX-License-Identifier: GPL-3.0-or-later
//! How fast this machine captures and encodes its screen.
//!
//! `cargo run --release -p geserdesk-video --example probe [seconds] [width height] [fps Mbit/s] [file.h264]`
//!
//! Encodes that many pictures a second (30 unless said) whether or not the screen changes.
//! The pictures go nowhere unless a file is named.

use std::io::Write;
use std::time::{Duration, Instant};

use geserdesk_proto::Size;
use geserdesk_video::{open, Settings};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .init();
    geserdesk_platform::monitors::init_process();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |i: usize, or: i32| args.get(i).and_then(|a| a.parse().ok()).unwrap_or(or);
    let seconds = number(0, 5) as u64;
    let max = Size::new(number(1, 1920), number(2, 1080));
    let fps = number(3, 30).max(1) as u32;
    let megabits = number(4, 12).max(1) as u32;
    let mut file = args.get(5).map(std::fs::File::create).transpose()?;

    let monitor = geserdesk_platform::monitors::monitors()?
        .into_iter()
        .find(|m| (m.x, m.y) == (0, 0))
        .ok_or("no primary monitor")?;
    let began = Instant::now();
    let mut source = open(Settings {
        monitor,
        max,
        bits_per_second: megabits * 1_000_000,
        fps,
    })?;
    println!("open: {:?}, size {:?}", began.elapsed(), source.size());

    source.wait(Duration::from_secs(1))?;
    let (mut took, mut bytes, mut keys, mut none, mut fresh) = (Vec::new(), 0, 0, 0, 0);
    let began = Instant::now();
    let mut due = began;
    while began.elapsed() < Duration::from_secs(seconds) {
        fresh += u32::from(source.wait(Duration::ZERO)?);
        let at = Instant::now();
        match source.encode()? {
            Some(e) => {
                took.push(at.elapsed());
                bytes += e.data.len();
                keys += u32::from(e.key);
                if let Some(f) = &mut file {
                    f.write_all(&e.data)?;
                }
            }
            None => none += 1,
        }
        due += Duration::from_nanos(1_000_000_000 / u64::from(fps));
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
    }
    let real = began.elapsed().as_secs_f64();
    took.sort();
    let at = |p: usize| took.get(took.len().saturating_sub(1) * p / 100);
    println!(
        "pictures: {} ({:.1}/s), changed {fresh}, keys {keys}, held back {none}",
        took.len(),
        took.len() as f64 / real
    );
    println!(
        "convert + encode: median {:?}, 95% {:?}, worst {:?}",
        at(50),
        at(95),
        at(100)
    );
    println!("bits/s: {:.1} M", bytes as f64 * 8.0 / real / 1e6);
    Ok(())
}
