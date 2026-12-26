// SPDX-License-Identifier: GPL-3.0-or-later
//! The "Wireless monitor" window: receive the server's screen and hand the pictures to
//! the page, which decodes them.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use geserdesk_app::screen::{watch, Order, VideoEvent, VideoMode, Wish};
use geserdesk_proto::{Rect, Size};
use serde::Serialize;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{State, WebviewWindow};
use tokio::sync::mpsc;

use crate::state::AppState;

/// The screen being shown, if any. One at a time: there is one window for it.
#[derive(Default)]
pub struct Showing {
    /// Closing the sender ends the connection.
    now: Mutex<Option<(u32, mpsc::UnboundedSender<Order>)>>,
    last: AtomicU32,
}

impl Showing {
    pub fn stop(&self) {
        *self.now.lock().unwrap() = None;
    }

    /// `id` keeps a late word about an earlier showing from reaching the present one.
    fn tell(&self, id: u32, order: Order) {
        if let Some((now, orders)) = self.now.lock().unwrap().as_ref() {
            if *now == id {
                let _ = orders.send(order);
            }
        }
    }
}

/// What the page is told, besides the pictures.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Word {
    Start {
        size: Size,
        monitors: Vec<Rect>,
        monitor: u32,
    },
    /// `why` is empty when it was asked to stop.
    Ended { why: Option<String>, retry: bool },
}

fn say(page: &Channel<InvokeResponseBody>, word: &Word) {
    if let Ok(json) = serde_json::to_string(word) {
        let _ = page.send(InvokeResponseBody::Json(json));
    }
}

/// A picture as the page reads it (`src/lib/video.ts`): 16 bytes, little endian, then
/// the H.264 data. The key flag (u8), three unused, the delay (u32), the number (u64).
fn pack(seq: u64, key: bool, delay_ms: u32, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + data.len());
    out.extend_from_slice(&[u8::from(key), 0, 0, 0]);
    out.extend_from_slice(&delay_ms.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(data);
    out
}

/// Show the server's screen, in place of what was shown before. Returns the id the page
/// uses with the commands below; pictures and [`Word`]s arrive through `page`.
#[tauri::command]
pub async fn screen_start(
    window: WebviewWindow,
    state: State<'_, AppState>,
    showing: State<'_, Showing>,
    mode: VideoMode,
    monitor: Option<u32>,
    page: Channel<InvokeResponseBody>,
) -> Result<u32, String> {
    // The screen the window is on is the one the picture will fill.
    let size = window
        .current_monitor()
        .ok()
        .flatten()
        .map_or(Size::new(1920, 1080), |m| {
            Size::new(m.size().width as i32, m.size().height as i32)
        });
    let opts = (&state.settings().client).into();
    let id = showing.last.fetch_add(1, Ordering::SeqCst) + 1;
    let (orders, orders_rx) = mpsc::unbounded_channel();
    *showing.now.lock().unwrap() = Some((id, orders));

    let wish = Wish {
        mode,
        monitor,
        size,
    };
    tauri::async_runtime::spawn(async move {
        let to_page = page.clone();
        let ended = watch(&opts, wish, orders_rx, move |event| match event {
            VideoEvent::Start {
                size,
                monitors,
                monitor,
            } => say(
                &to_page,
                &Word::Start {
                    size,
                    monitors,
                    monitor,
                },
            ),
            VideoEvent::Frame {
                seq,
                key,
                delay_ms,
                data,
            } => {
                let _ = to_page.send(InvokeResponseBody::Raw(pack(seq, key, delay_ms, &data)));
            }
        })
        .await;
        let word = match ended {
            Ok(()) => Word::Ended {
                why: None,
                retry: false,
            },
            Err(e) => {
                tracing::info!(why = %e.why, "the server's screen is no longer shown");
                Word::Ended {
                    why: Some(e.why),
                    retry: e.retry,
                }
            }
        };
        say(&page, &word);
    });
    Ok(id)
}

/// Picture `seq` is on the screen; the server may send another.
#[tauri::command]
pub fn screen_shown(showing: State<'_, Showing>, id: u32, seq: u64) {
    showing.tell(id, Order::Shown(seq));
}

/// The page cannot decode from here on without a picture that stands alone.
#[tauri::command]
pub fn screen_keyframe(showing: State<'_, Showing>, id: u32) {
    showing.tell(id, Order::Keyframe);
}

#[tauri::command]
pub fn screen_stop(showing: State<'_, Showing>) {
    showing.stop();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_laid_out_as_the_page_reads_it() {
        let packed = pack(0x0102, true, 7, &[9, 8]);
        assert_eq!(
            packed,
            [1, 0, 0, 0, 7, 0, 0, 0, 2, 1, 0, 0, 0, 0, 0, 0, 9, 8]
        );
    }

    #[test]
    fn a_late_word_about_an_earlier_showing_goes_nowhere() {
        let showing = Showing::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        *showing.now.lock().unwrap() = Some((2, tx));
        showing.tell(1, Order::Shown(5));
        showing.tell(2, Order::Shown(6));
        assert_eq!(rx.try_recv().unwrap(), Order::Shown(6));
        assert!(rx.try_recv().is_err());
        showing.stop();
        assert!(rx.try_recv().is_err() && rx.is_closed());
    }
}
