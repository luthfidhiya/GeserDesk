// SPDX-License-Identifier: GPL-3.0-or-later
//! Showing this machine's screen on a client: a copy of a monitor, or a monitor of its
//! own.
//!
//! Each viewer has a connection to itself (see [`geserdesk_proto::video`]) and a thread
//! that captures and encodes. Three rules keep it responsive:
//!
//! * at most [`MAX_IN_FLIGHT`] pictures are on their way at once. While they are, the
//!   screen may change as it likes: the next picture sent is the newest, never a queue;
//! * the bitrate follows how long pictures take to arrive ([`Rate`]);
//! * a screen that stops changing is sent a few more times, so what had to be coarse
//!   while it moved becomes sharp.
//!
//! Seeing a screen gives away more than sharing a keyboard, so a client must be allowed
//! to by name (`share_screen` in the config, off by default), on top of being trusted
//! and connected. All of it is checked again whenever any of it changes.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use geserdesk_proto::video::refusal;
use geserdesk_proto::{
    ClientMsg, CodecError, MessageStream, Rect, ServerMsg, Size, Version, VideoMode,
    PROTOCOL_VERSION,
};
use geserdesk_tls::Fingerprint;
use geserdesk_video::virtual_display::{self, Support, VirtualDisplay};
use geserdesk_video::{Encoded, Settings, VideoError, VideoSource};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::hub::Hub;
use crate::net::{TlsContext, KEEPALIVE_INTERVAL, KEEPALIVE_MISSES};
use crate::trust::Verdict;

const FPS: u32 = 30;
/// Pictures sent and not yet on the client's screen.
const MAX_IN_FLIGHT: u32 = 3;
/// A still screen is sent this many more times, this far apart.
const REFINEMENTS: u32 = 6;
const REFINE_EVERY: Duration = Duration::from_millis(120);
/// A picture that cannot be handed to the network in this time: the client is gone.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// After a connection breaks, the extra monitor waits this long for its client to come
/// back, so the windows on it are not thrown about by a moment without Wi-Fi.
const GRACE: Duration = Duration::from_secs(6);
/// A monitor that changes (a new resolution) is gone for a moment.
const REOPEN_TRIES: u32 = 10;
const REOPEN_EVERY: Duration = Duration::from_millis(400);

/// What the session needs of this machine; tests bring their own.
pub trait Screens: Send + Sync {
    fn monitors(&self) -> Vec<Rect>;
    /// Called on the thread that will use the source.
    fn open(&self, settings: Settings) -> Result<Box<dyn VideoSource>, VideoError>;
    fn extra_support(&self) -> Support;
    fn attach_extra(&self, size: Size) -> Result<Box<dyn ExtraMonitor>, VideoError>;
}

/// The extra monitor, on the desktop until dropped.
pub trait ExtraMonitor: Send {
    fn place(&self) -> Option<Rect>;
}

impl ExtraMonitor for VirtualDisplay {
    fn place(&self) -> Option<Rect> {
        VirtualDisplay::place(self)
    }
}

struct RealScreens;

/// Where the extra monitor's place is remembered (see [`virtual_display::recover`]).
fn memory() -> PathBuf {
    geserdesk_tls::default_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("virtual-display")
}

impl Screens for RealScreens {
    fn monitors(&self) -> Vec<Rect> {
        geserdesk_platform::monitors().unwrap_or_default()
    }

    fn open(&self, settings: Settings) -> Result<Box<dyn VideoSource>, VideoError> {
        geserdesk_video::open(settings)
    }

    fn extra_support(&self) -> Support {
        virtual_display::support()
    }

    fn attach_extra(&self, size: Size) -> Result<Box<dyn ExtraMonitor>, VideoError> {
        let extra = VirtualDisplay::attach(size, &self.monitors(), &memory())?;
        Ok(Box::new(extra))
    }
}

/// Take off an extra monitor that a server which died left on the desktop.
pub fn recover_extra_monitor() {
    virtual_display::recover(&memory());
}

/// What a front end says about the extra monitor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtraSupport {
    #[default]
    Unsupported,
    NoDriver,
    Ready,
}

struct Extra {
    owner: String,
    size: Size,
    monitor: Box<dyn ExtraMonitor>,
    /// A session shows it now.
    shown: bool,
    /// Goes up whenever a session takes or leaves it, so a timer started for one
    /// departure does nothing after a return.
    turn: u64,
}

/// Who may see this machine's screen, and who does.
pub struct VideoDesk {
    screens: Mutex<Arc<dyn Screens>>,
    allowed: Mutex<HashSet<String>>,
    watching: Mutex<HashMap<String, VideoMode>>,
    extra: Mutex<Option<Extra>>,
    /// The server stopped: no monitor is made any more.
    closed: Mutex<bool>,
    /// Goes up when anything that decides who may watch has changed.
    changed: watch::Sender<u64>,
}

impl Default for VideoDesk {
    fn default() -> Self {
        Self {
            screens: Mutex::new(Arc::new(RealScreens)),
            allowed: Mutex::default(),
            watching: Mutex::default(),
            extra: Mutex::new(None),
            closed: Mutex::new(false),
            changed: watch::channel(0).0,
        }
    }
}

impl VideoDesk {
    /// Use other screens than this machine's (tests).
    pub fn set_screens(&self, screens: Arc<dyn Screens>) {
        *self.screens.lock().unwrap() = screens;
    }

    fn screens(&self) -> Arc<dyn Screens> {
        Arc::clone(&self.screens.lock().unwrap())
    }

    /// The clients the config allows.
    pub fn load_allowed(&self, names: impl IntoIterator<Item = String>) {
        *self.allowed.lock().unwrap() = names.into_iter().collect();
        self.poke();
    }

    /// Allow a client to see the screen, or stop it at once.
    pub fn set_allowed(&self, name: &str, allowed: bool) {
        let mut set = self.allowed.lock().unwrap();
        if allowed {
            set.insert(name.to_string());
        } else {
            set.remove(name);
        }
        drop(set);
        self.poke();
    }

    pub fn is_allowed(&self, name: &str) -> bool {
        self.allowed.lock().unwrap().contains(name)
    }

    /// What `name` is being shown now.
    pub fn watching(&self, name: &str) -> Option<VideoMode> {
        self.watching.lock().unwrap().get(name).copied()
    }

    pub fn extra_support(&self) -> ExtraSupport {
        match self.screens().extra_support() {
            Support::Ready => ExtraSupport::Ready,
            Support::NoDriver => ExtraSupport::NoDriver,
            Support::Unsupported => ExtraSupport::Unsupported,
        }
    }

    /// Make every session check again whether it may go on.
    pub fn poke(&self) {
        self.changed.send_modify(|n| *n += 1);
    }

    /// The server is stopping: the extra monitor goes now, not when its time is up.
    pub fn close(&self) {
        *self.closed.lock().unwrap() = true;
        let extra = self.extra.lock().unwrap().take();
        drop(extra);
    }

    fn extra_place(&self) -> Option<Rect> {
        self.extra
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|e| e.monitor.place())
    }

    /// Have the extra monitor there for `name`: the one it left a moment ago, or a new
    /// one. Changing the desktop takes a while, so not for an async thread.
    fn take_extra(&self, name: &str, size: Size) -> Result<(), &'static str> {
        let mut slot = self.extra.lock().unwrap();
        if let Some(extra) = slot.as_mut() {
            if extra.shown && extra.owner != name {
                return Err(refusal::EXTENDED);
            }
            if extra.owner == name && extra.size == size && extra.monitor.place().is_some() {
                extra.shown = true;
                extra.turn += 1;
                return Ok(());
            }
        }
        let turn = slot.take().map_or(0, |old| old.turn) + 1;
        if *self.closed.lock().unwrap() {
            return Err(refusal::FAILED);
        }
        let monitor = self.screens().attach_extra(size).map_err(|e| {
            warn!(error = %e, "no extra monitor");
            refusal_for(&e)
        })?;
        *slot = Some(Extra {
            owner: name.to_string(),
            size,
            monitor,
            shown: true,
            turn,
        });
        Ok(())
    }

    /// The session showing it ended. Returns the turn a timer must still find.
    fn leave_extra(&self, name: &str) -> Option<u64> {
        let mut slot = self.extra.lock().unwrap();
        let extra = slot.as_mut().filter(|e| e.owner == name)?;
        extra.shown = false;
        extra.turn += 1;
        Some(extra.turn)
    }

    /// Take the monitor off unless someone came back for it since `turn`.
    fn drop_extra(&self, turn: u64) -> bool {
        let mut slot = self.extra.lock().unwrap();
        if slot.as_ref().is_some_and(|e| e.turn == turn && !e.shown) {
            *slot = None;
            return true;
        }
        false
    }
}

fn refusal_for(e: &VideoError) -> &'static str {
    match e {
        VideoError::NoDriver => refusal::NO_DRIVER,
        VideoError::Unsupported => refusal::UNSUPPORTED,
        _ => refusal::FAILED,
    }
}

/// How many bits a second the network takes, judged by how long pictures need to reach
/// the screen: down quickly when they are late, up slowly while they are not.
#[derive(Debug)]
struct Rate {
    bps: u32,
    changed: Instant,
}

impl Rate {
    const START: u32 = 8_000_000;
    const MIN: u32 = 1_000_000;
    const MAX: u32 = 20_000_000;
    const LATE: Duration = Duration::from_millis(140);
    const EASY: Duration = Duration::from_millis(70);

    fn new(now: Instant) -> Self {
        Self {
            bps: Self::START,
            changed: now,
        }
    }

    /// A picture took `delay`; the new rate if it should change.
    fn arrived(&mut self, delay: Duration, now: Instant) -> Option<u32> {
        let since = now.duration_since(self.changed);
        let next = if delay > Self::LATE && since > Duration::from_millis(400) {
            (self.bps / 10 * 7).max(Self::MIN)
        } else if delay < Self::EASY && since > Duration::from_secs(2) {
            (self.bps / 100 * 115).min(Self::MAX)
        } else {
            return None;
        };
        self.changed = now;
        (next != self.bps).then(|| {
            self.bps = next;
            next
        })
    }
}

/// Holds a viewer's place in the desk; what it set up is undone when it goes, however
/// the session ends.
struct Viewer {
    hub: Arc<Hub>,
    name: String,
    mode: VideoMode,
    /// The connection broke rather than being closed: the client may be right back.
    broken: bool,
}

impl Viewer {
    fn enter(hub: &Arc<Hub>, name: &str, mode: VideoMode) -> Option<Self> {
        let mut watching = hub.video.watching.lock().unwrap();
        if watching.contains_key(name) {
            return None;
        }
        watching.insert(name.to_string(), mode);
        Some(Self {
            hub: Arc::clone(hub),
            name: name.to_string(),
            mode,
            broken: false,
        })
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        let hub = Arc::clone(&self.hub);
        hub.video.watching.lock().unwrap().remove(&self.name);
        info!(name = %self.name, "no longer sharing the screen");
        if self.mode != VideoMode::Extend {
            return;
        }
        let Some(turn) = hub.video.leave_extra(&self.name) else {
            hub.set_paused(&self.name, false);
            return;
        };
        let wait = if self.broken { GRACE } else { Duration::ZERO };
        let name = self.name.clone();
        // Not a task: one could be dropped with the runtime, and the monitor stay.
        std::thread::spawn(move || {
            std::thread::sleep(wait);
            if hub.video.drop_extra(turn) {
                hub.set_paused(&name, false);
                hub.apply_local_monitors(hub.video.screens().monitors());
            }
        });
    }
}

/// What the capture thread is told.
enum Order {
    /// This many pictures arrived; as many more may go.
    Credit(u32),
    Key,
    Rate(u32),
}

/// What it says.
enum Report {
    Start {
        size: Size,
        monitors: Vec<Rect>,
        monitor: u32,
    },
    Picture {
        picture: Encoded,
        began: Instant,
    },
    Failed(VideoError),
}

/// What it should capture.
#[derive(Clone, Copy)]
struct Wanted {
    mode: VideoMode,
    monitor: Option<u32>,
    max: Size,
}

/// The monitor to capture among `monitors`: the one asked for, else the primary (the one
/// at the origin), else the first.
fn choose(monitors: &[Rect], wanted: Option<u32>) -> Option<u32> {
    wanted
        .filter(|i| (*i as usize) < monitors.len())
        .or_else(|| {
            let primary = monitors.iter().position(|m| (m.x, m.y) == (0, 0));
            primary
                .or((!monitors.is_empty()).then_some(0))
                .map(|i| i as u32)
        })
}

/// A source that is ready, this machine's monitors, and which of them it captures.
type Opened = (Box<dyn VideoSource>, Vec<Rect>, u32);

fn open_source(hub: &Hub, wanted: Wanted, bps: u32) -> Result<Opened, VideoError> {
    let screens = hub.video.screens();
    let monitors = screens.monitors();
    let index = match wanted.mode {
        VideoMode::Mirror => choose(&monitors, wanted.monitor),
        VideoMode::Extend => {
            let place = hub.video.extra_place().ok_or(VideoError::Lost)?;
            monitors.iter().position(|m| *m == place).map(|i| i as u32)
        }
    }
    .ok_or(VideoError::NoMonitor)?;
    let source = screens.open(Settings {
        monitor: monitors[index as usize],
        max: wanted.max,
        bits_per_second: bps,
        fps: FPS,
    })?;
    Ok((source, monitors, index))
}

/// The capture thread: until `orders` or `reports` is dropped, or it cannot go on.
fn capture(
    hub: &Hub,
    wanted: Wanted,
    orders: &std_mpsc::Receiver<Order>,
    reports: &mpsc::UnboundedSender<Report>,
) {
    let mut credits = MAX_IN_FLIGHT;
    let mut bps = Rate::START;
    let mut failures = 0;
    loop {
        let (mut source, monitors, monitor) = match open_source(hub, wanted, bps) {
            Ok(opened) => opened,
            // Never seen it work: say so at once, unless a monitor is only just settling.
            Err(e) => {
                failures += 1;
                let settling = matches!(e, VideoError::Lost | VideoError::NoMonitor);
                if failures >= if settling { REOPEN_TRIES } else { 2 } {
                    let _ = reports.send(Report::Failed(e));
                    return;
                }
                debug!(error = %e, "the monitor is not ready");
                std::thread::sleep(REOPEN_EVERY);
                if reports.is_closed() {
                    return;
                }
                continue;
            }
        };
        let start = Report::Start {
            size: source.size(),
            monitors,
            monitor,
        };
        if reports.send(start).is_err() {
            return;
        }
        match pump(
            source.as_mut(),
            &mut credits,
            &mut bps,
            &mut failures,
            orders,
            reports,
        ) {
            None => return,
            Some(VideoError::Lost) => info!("the shared monitor changed; capturing it again"),
            Some(e) => {
                warn!(error = %e, "capturing the screen stopped; trying again");
                failures += 1;
                if failures >= REOPEN_TRIES {
                    let _ = reports.send(Report::Failed(e));
                    return;
                }
            }
        }
        std::thread::sleep(REOPEN_EVERY);
    }
}

/// Send pictures of an open source. `None` when nobody wants them any more.
fn pump(
    source: &mut dyn VideoSource,
    credits: &mut u32,
    bps: &mut u32,
    failures: &mut u32,
    orders: &std_mpsc::Receiver<Order>,
    reports: &mpsc::UnboundedSender<Report>,
) -> Option<VideoError> {
    let gap = Duration::from_secs(1) / FPS;
    let mut last = Instant::now().checked_sub(gap).unwrap_or_else(Instant::now);
    let mut key = true; // a new source starts with one by itself
    let mut refine = REFINEMENTS;
    loop {
        // While pictures wait on the network there is nothing to do but listen.
        let patience = if *credits == 0 {
            Duration::from_millis(20)
        } else {
            Duration::ZERO
        };
        let mut next = orders.recv_timeout(patience);
        loop {
            match next {
                Ok(Order::Credit(n)) => *credits = (*credits + n).min(MAX_IN_FLIGHT),
                Ok(Order::Key) => {
                    source.request_key();
                    key = true;
                }
                Ok(Order::Rate(n)) => {
                    *bps = n;
                    source.set_bitrate(n);
                }
                Err(std_mpsc::RecvTimeoutError::Timeout) => break,
                Err(std_mpsc::RecvTimeoutError::Disconnected) => return None,
            }
            next = orders.recv_timeout(Duration::ZERO);
        }

        let fresh = match source.wait(Duration::from_millis(20)) {
            Ok(fresh) => fresh,
            Err(e) => return Some(e),
        };
        if *credits == 0 {
            continue;
        }
        let since = last.elapsed();
        if fresh {
            if since < gap {
                std::thread::sleep(gap - since);
                // Whatever came in the meantime is newer.
                if let Err(e) = source.wait(Duration::ZERO) {
                    return Some(e);
                }
            }
            refine = REFINEMENTS;
        } else if !key {
            if refine == 0 || since < REFINE_EVERY {
                continue;
            }
            refine -= 1;
        }

        let began = Instant::now();
        match source.encode() {
            Ok(Some(picture)) => {
                key = false;
                *failures = 0;
                *credits -= 1;
                if reports.send(Report::Picture { picture, began }).is_err() {
                    return None;
                }
            }
            Ok(None) => {}
            Err(e) => return Some(e),
        }
        last = began;
    }
}

/// The first message of a video connection.
pub(crate) struct VideoRequest {
    pub version: Version,
    pub name: String,
    pub mode: VideoMode,
    pub monitor: Option<u32>,
    pub size: Size,
}

/// Why `name` may not (or no longer) see the screen.
fn refused(
    hub: &Hub,
    tls: Option<&TlsContext>,
    fp: Option<&Fingerprint>,
    name: &str,
) -> Option<&'static str> {
    let Some(tls) = tls else {
        return Some(refusal::NO_TLS);
    };
    // Not noted as a request to approve: that is what the ordinary connection is for.
    if !fp.is_some_and(|fp| tls.trust.check(name, fp) == Verdict::Trusted) {
        return Some(refusal::NOT_TRUSTED);
    }
    if !hub.video.is_allowed(name) || hub.is_disabled(name) {
        return Some(refusal::NOT_ALLOWED);
    }
    (!hub.contains(name)).then_some(refusal::NOT_CONNECTED)
}

async fn reject<S>(ms: &mut MessageStream<S>, reason: &str) -> anyhow::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    ms.send(&ServerMsg::Rejected {
        reason: reason.to_string(),
    })
    .await?;
    Ok(())
}

/// Whether the client closed the connection properly, now that nothing can be sent on it:
/// then its goodbye is behind what it said last. A connection that broke has none.
async fn said_goodbye<S>(ms: &mut MessageStream<S>) -> bool
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        match tokio::time::timeout(Duration::from_millis(200), ms.recv::<ClientMsg>()).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => return matches!(e, CodecError::Closed),
            Err(_) => return false,
        }
    }
}

/// Serve one video connection, from its first message to its end.
pub(crate) async fn serve<S>(
    ms: &mut MessageStream<S>,
    request: VideoRequest,
    fp: Option<Fingerprint>,
    hub: Arc<Hub>,
    tls: Option<Arc<TlsContext>>,
) -> anyhow::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let VideoRequest {
        version,
        name,
        mode,
        monitor,
        size,
    } = request;
    if PROTOCOL_VERSION.negotiate(version).is_err() {
        ms.send(&ServerMsg::Incompatible {
            server_version: PROTOCOL_VERSION,
        })
        .await?;
        return Ok(());
    }
    // From before the check, so nothing that changes right after it is missed.
    let mut changed = hub.video.changed.subscribe();
    if let Some(why) = refused(&hub, tls.as_deref(), fp.as_ref(), &name) {
        info!(%name, why, "not sharing the screen");
        return reject(ms, why).await;
    }
    let Some(mut viewer) = Viewer::enter(&hub, &name, mode) else {
        return reject(ms, refusal::BUSY).await;
    };
    // A client may say anything; past this no screen is real.
    let max = Size::new(size.w.clamp(320, 7680), size.h.clamp(240, 4320));

    if mode == VideoMode::Extend {
        // Before the desktop changes, so the cursor is never on both sides of it.
        hub.set_paused(&name, true);
        let (h, n) = (Arc::clone(&hub), name.clone());
        let taken = tokio::task::spawn_blocking(move || {
            let taken = h.video.take_extra(&n, max);
            if taken.is_ok() {
                h.apply_local_monitors(h.video.screens().monitors());
            }
            // The session was dropped while the desktop was changing.
            if h.video.watching(&n).is_none() {
                if let Some(turn) = h.video.leave_extra(&n) {
                    h.video.drop_extra(turn);
                }
            }
            taken
        })
        .await?;
        if let Err(why) = taken {
            return reject(ms, why).await;
        }
    }
    info!(%name, ?mode, "sharing the screen");

    let (orders, orders_rx) = std_mpsc::channel();
    let (reports_tx, mut reports) = mpsc::unbounded_channel();
    let wanted = Wanted { mode, monitor, max };
    let for_thread = Arc::clone(&hub);
    std::thread::Builder::new()
        .name("geserdesk-video".into())
        .spawn(move || capture(&for_thread, wanted, &orders_rx, &reports_tx))?;

    let mut on_the_way: VecDeque<(u64, Instant)> = VecDeque::new();
    let mut seq = 0u64;
    let mut delay = Duration::ZERO;
    let mut rate = Rate::new(Instant::now());
    let mut ticker = tokio::time::interval(KEEPALIVE_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut missed = 0;

    loop {
        let out = tokio::select! {
            report = reports.recv() => match report {
                Some(Report::Start { size, monitors, monitor }) => {
                    ServerMsg::VideoStart { size, monitors, monitor }
                }
                Some(Report::Picture { picture, began }) => {
                    seq += 1;
                    on_the_way.push_back((seq, began));
                    ServerMsg::VideoFrame {
                        seq,
                        key: picture.key,
                        delay_ms: delay.as_millis().min(u128::from(u32::MAX)) as u32,
                        data: picture.data,
                    }
                }
                Some(Report::Failed(e)) => {
                    warn!(%name, error = %e, "could not share the screen");
                    return reject(ms, refusal_for(&e)).await;
                }
                None => return reject(ms, refusal::FAILED).await,
            },
            _ = changed.changed() => {
                match refused(&hub, tls.as_deref(), fp.as_ref(), &name) {
                    None => continue,
                    Some(why) => {
                        info!(%name, why, "stopped sharing the screen");
                        viewer.broken = why == refusal::NOT_CONNECTED;
                        return reject(ms, why).await;
                    }
                }
            }
            _ = ticker.tick() => {
                missed += 1;
                if missed > KEEPALIVE_MISSES {
                    viewer.broken = true;
                    anyhow::bail!("the video client missed {KEEPALIVE_MISSES} keep-alives");
                }
                ServerMsg::KeepAlive
            }
            msg = ms.recv::<ClientMsg>() => {
                missed = 0;
                match msg {
                    Ok(ClientMsg::VideoAck { seq }) => {
                        let mut arrived = 0;
                        while let Some(&(s, began)) = on_the_way.front() {
                            if s > seq {
                                break;
                            }
                            on_the_way.pop_front();
                            arrived += 1;
                            delay = began.elapsed();
                        }
                        if arrived > 0 {
                            let _ = orders.send(Order::Credit(arrived));
                            if let Some(bps) = rate.arrived(delay, Instant::now()) {
                                debug!(%name, bps, ?delay, "video bitrate");
                                let _ = orders.send(Order::Rate(bps));
                            }
                        }
                    }
                    Ok(ClientMsg::VideoKeyframe) => {
                        let _ = orders.send(Order::Key);
                    }
                    Ok(_) => {}
                    Err(CodecError::Closed) => return Ok(()),
                    Err(e) => {
                        viewer.broken = true;
                        return Err(e.into());
                    }
                }
                continue;
            }
        };
        match tokio::time::timeout(SEND_TIMEOUT, ms.send(&out)).await {
            Ok(Ok(())) => {}
            // It said goodbye while this was on its way out.
            Ok(Err(_)) if said_goodbye(ms).await => return Ok(()),
            Ok(Err(e)) => {
                viewer.broken = true;
                return Err(e.into());
            }
            Err(_) => {
                viewer.broken = true;
                anyhow::bail!("the video client takes no more data");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::{HubEvent, Registration};
    use geserdesk_tls::Identity;
    use std::sync::atomic::{AtomicU32, Ordering};
    use tokio::io::DuplexStream;
    use tokio::task::JoinHandle;

    const DESK: Rect = Rect::new(0, 0, 1920, 1080);
    const EXTRA: Rect = Rect::new(1920, 0, 1280, 720);

    /// Screens made of numbers: the picture is the number of the last change.
    #[derive(Default)]
    struct Fake {
        shown: AtomicU32,
        attached: AtomicU32,
        detached: Arc<AtomicU32>,
        keys_asked: Arc<AtomicU32>,
    }

    struct FakeSource {
        fake: Arc<Fake>,
        size: Size,
        sent: Option<u32>,
        key: bool,
    }

    impl VideoSource for FakeSource {
        fn size(&self) -> Size {
            self.size
        }
        fn wait(&mut self, timeout: Duration) -> Result<bool, VideoError> {
            if self.sent != Some(self.fake.shown.load(Ordering::SeqCst)) {
                return Ok(true);
            }
            std::thread::sleep(timeout.min(Duration::from_millis(2)));
            Ok(false)
        }
        fn encode(&mut self) -> Result<Option<Encoded>, VideoError> {
            let now = self.fake.shown.load(Ordering::SeqCst);
            self.sent = Some(now);
            Ok(Some(Encoded {
                key: std::mem::take(&mut self.key),
                data: now.to_le_bytes().to_vec(),
            }))
        }
        fn request_key(&mut self) {
            self.key = true;
            self.fake.keys_asked.fetch_add(1, Ordering::SeqCst);
        }
        fn set_bitrate(&mut self, _: u32) {}
    }

    struct FakeExtra(Arc<AtomicU32>);

    impl ExtraMonitor for FakeExtra {
        fn place(&self) -> Option<Rect> {
            Some(EXTRA)
        }
    }

    impl Drop for FakeExtra {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct FakeScreens(Arc<Fake>);

    impl Screens for FakeScreens {
        fn monitors(&self) -> Vec<Rect> {
            vec![DESK, EXTRA]
        }
        fn open(&self, s: Settings) -> Result<Box<dyn VideoSource>, VideoError> {
            Ok(Box::new(FakeSource {
                fake: Arc::clone(&self.0),
                size: Size::new(s.monitor.w, s.monitor.h),
                sent: None,
                key: true,
            }))
        }
        fn extra_support(&self) -> Support {
            Support::Ready
        }
        fn attach_extra(&self, _: Size) -> Result<Box<dyn ExtraMonitor>, VideoError> {
            self.0.attached.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeExtra(Arc::clone(&self.0.detached))))
        }
    }

    struct Rig {
        hub: Arc<Hub>,
        tls: Arc<TlsContext>,
        fp: Fingerprint,
        fake: Arc<Fake>,
        client: Option<Registration>,
    }

    type Session = (MessageStream<DuplexStream>, JoinHandle<anyhow::Result<()>>);

    impl Rig {
        /// A server with "tv" trusted, connected and allowed.
        fn new() -> Self {
            let server = Identity::generate("s").unwrap();
            let fp = Identity::generate("c").unwrap().fingerprint();
            let trusted = [("tv".to_string(), fp)].into_iter().collect();
            let tls = TlsContext::from_identity(&server, trusted).unwrap();
            let hub = Hub::new();
            let fake = Arc::new(Fake::default());
            hub.video
                .set_screens(Arc::new(FakeScreens(Arc::clone(&fake))));
            hub.video.set_allowed("tv", true);
            let client = hub.register("tv", vec![DESK]);
            Self {
                hub,
                tls,
                fp,
                fake,
                client,
            }
        }

        fn watch_as(&self, mode: VideoMode, fp: Fingerprint, tls: bool) -> Session {
            self.watch_through(1 << 20, mode, fp, tls)
        }

        /// Over a connection that holds `room` bytes nobody has read yet.
        fn watch_through(
            &self,
            room: usize,
            mode: VideoMode,
            fp: Fingerprint,
            tls: bool,
        ) -> Session {
            let (a, b) = tokio::io::duplex(room);
            let request = VideoRequest {
                version: PROTOCOL_VERSION,
                name: "tv".into(),
                mode,
                monitor: None,
                size: Size::new(1280, 720),
            };
            let hub = Arc::clone(&self.hub);
            let tls = tls.then(|| Arc::clone(&self.tls));
            let task = tokio::spawn(async move {
                serve(&mut MessageStream::new(b), request, Some(fp), hub, tls).await
            });
            (MessageStream::new(a), task)
        }

        fn watch(&self, mode: VideoMode) -> Session {
            self.watch_as(mode, self.fp, true)
        }
    }

    /// The next message that is not a keep-alive, or `None` if none comes for a while.
    async fn next(ms: &mut MessageStream<DuplexStream>) -> Option<ServerMsg> {
        loop {
            let got = tokio::time::timeout(Duration::from_millis(600), ms.recv()).await;
            match got.ok()?.ok()? {
                ServerMsg::KeepAlive => {}
                other => return Some(other),
            }
        }
    }

    async fn refusal_of(session: Session) -> String {
        let (mut ms, _task) = session;
        match next(&mut ms).await {
            Some(ServerMsg::Rejected { reason }) => reason,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    async fn frame(ms: &mut MessageStream<DuplexStream>) -> Option<(u64, bool, u32)> {
        match next(ms).await? {
            ServerMsg::VideoFrame { seq, key, data, .. } => {
                Some((seq, key, u32::from_le_bytes(data.try_into().unwrap())))
            }
            other => panic!("expected a picture, got {other:?}"),
        }
    }

    async fn until(what: &str, mut done: impl FnMut() -> bool) {
        for _ in 0..200 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never happened: {what}");
    }

    #[tokio::test]
    async fn only_a_trusted_connected_and_allowed_client_sees_the_screen() {
        let mut rig = Rig::new();
        let mirror = VideoMode::Mirror;
        let stranger = Identity::generate("x").unwrap().fingerprint();

        assert_eq!(
            refusal_of(rig.watch_as(mirror, stranger, true)).await,
            refusal::NOT_TRUSTED
        );
        assert!(
            rig.tls.trust.pending().is_empty(),
            "a stranger asking for video is not offered for approval"
        );
        assert_eq!(
            refusal_of(rig.watch_as(mirror, rig.fp, false)).await,
            refusal::NO_TLS
        );
        rig.hub.video.set_allowed("tv", false);
        assert_eq!(refusal_of(rig.watch(mirror)).await, refusal::NOT_ALLOWED);
        rig.hub.video.set_allowed("tv", true);
        rig.hub.set_disabled("tv", true);
        assert_eq!(refusal_of(rig.watch(mirror)).await, refusal::NOT_ALLOWED);
        rig.hub.set_disabled("tv", false);
        rig.client = None;
        assert_eq!(refusal_of(rig.watch(mirror)).await, refusal::NOT_CONNECTED);
        assert_eq!(rig.hub.video.watching("tv"), None);
    }

    #[tokio::test]
    async fn a_client_that_does_not_answer_gets_three_pictures_and_then_the_newest() {
        let rig = Rig::new();
        let (mut ms, _task) = rig.watch(VideoMode::Mirror);
        assert_eq!(
            next(&mut ms).await,
            Some(ServerMsg::VideoStart {
                size: Size::new(1920, 1080),
                monitors: vec![DESK, EXTRA],
                monitor: 0,
            })
        );
        assert_eq!(rig.hub.video.watching("tv"), Some(VideoMode::Mirror));
        assert_eq!(
            frame(&mut ms).await,
            Some((1, true, 0)),
            "a key frame first"
        );
        rig.fake.shown.store(1, Ordering::SeqCst);
        assert!(frame(&mut ms).await.is_some());
        assert!(frame(&mut ms).await.is_some());
        for n in 2..50 {
            rig.fake.shown.store(n, Ordering::SeqCst);
        }
        assert_eq!(frame(&mut ms).await, None, "a fourth was sent unanswered");

        ms.send(&ClientMsg::VideoAck { seq: 3 }).await.unwrap();
        let (seq, _, shows) = frame(&mut ms).await.unwrap();
        assert_eq!((seq, shows), (4, 49), "old pictures were queued");
    }

    #[tokio::test]
    async fn a_still_screen_is_sharpened_a_few_times_and_then_costs_nothing() {
        let rig = Rig::new();
        let (mut ms, _task) = rig.watch(VideoMode::Mirror);
        next(&mut ms).await.unwrap();
        let mut count = 0;
        while let Some((seq, ..)) = frame(&mut ms).await {
            count += 1;
            ms.send(&ClientMsg::VideoAck { seq }).await.unwrap();
        }
        assert_eq!(count, 1 + REFINEMENTS);

        ms.send(&ClientMsg::VideoKeyframe).await.unwrap();
        let (_, key, _) = frame(&mut ms).await.expect("asked for");
        assert!(key);
        assert_eq!(rig.fake.keys_asked.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn taking_the_permission_or_the_trust_away_stops_the_picture_at_once() {
        for revoke in [false, true] {
            let rig = Rig::new();
            let (mut ms, task) = rig.watch(VideoMode::Mirror);
            next(&mut ms).await.unwrap();
            frame(&mut ms).await.unwrap();
            let why = if revoke {
                rig.tls.trust.revoke("tv").unwrap();
                rig.hub.video.poke();
                refusal::NOT_TRUSTED
            } else {
                rig.hub.video.set_allowed("tv", false);
                refusal::NOT_ALLOWED
            };
            let reason = loop {
                match next(&mut ms).await {
                    Some(ServerMsg::VideoFrame { .. }) => {} // was already on its way
                    Some(ServerMsg::Rejected { reason }) => break reason,
                    other => panic!("{other:?}"),
                }
            };
            assert_eq!(reason, why);
            task.await.unwrap().unwrap();
            assert_eq!(rig.hub.video.watching("tv"), None);
        }
    }

    #[tokio::test]
    async fn an_extra_monitor_keeps_the_cursor_off_the_client_while_it_is_one() {
        let rig = Rig::new();
        let mut events = rig.hub.take_events().unwrap();
        assert!(matches!(events.try_recv(), Ok(HubEvent::Connected { .. })));
        let (mut ms, task) = rig.watch(VideoMode::Extend);
        match next(&mut ms).await {
            Some(ServerMsg::VideoStart { size, monitor, .. }) => {
                assert_eq!((size, monitor), (Size::new(1280, 720), 1));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            events.try_recv(),
            Ok(HubEvent::Disconnected("tv".into())),
            "the router still sends the cursor there"
        );
        assert!(matches!(
            events.try_recv(),
            Ok(HubEvent::LocalMonitors(m)) if m.len() == 2
        ));
        // It is still a client for everything else.
        assert!(rig.hub.contains("tv") && !rig.hub.is_disabled("tv"));

        drop(ms); // the window was closed
        task.await.unwrap().unwrap();
        let detached = &rig.fake.detached;
        until("the monitor is taken off", || {
            detached.load(Ordering::SeqCst) == 1
        })
        .await;
        until("the cursor may go there again", || {
            matches!(events.try_recv(), Ok(HubEvent::Connected { .. }))
        })
        .await;
    }

    #[tokio::test]
    async fn a_window_closed_while_a_picture_is_sent_is_not_a_broken_connection() {
        let rig = Rig::new();
        // Too little room for even the first message, so the server is stuck sending it.
        let (ms, task) = rig.watch_through(4, VideoMode::Extend, rig.fp, true);
        let fake = Arc::clone(&rig.fake);
        until("the monitor is there", || {
            fake.attached.load(Ordering::SeqCst) == 1
        })
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(ms);
        task.await.unwrap().unwrap();
        // Long before the time a broken connection is given.
        until("the monitor is taken off", || {
            fake.detached.load(Ordering::SeqCst) == 1
        })
        .await;
    }

    #[tokio::test]
    async fn a_client_back_in_time_finds_its_monitor_still_there() {
        let mut rig = Rig::new();
        let (mut ms, task) = rig.watch(VideoMode::Extend);
        next(&mut ms).await.unwrap();
        rig.client = None; // its Wi-Fi went, and both connections with it
        task.await.unwrap().unwrap();
        rig.client = rig.hub.register("tv", vec![DESK]);
        let (mut ms, _task) = rig.watch(VideoMode::Extend);
        assert!(matches!(
            next(&mut ms).await,
            Some(ServerMsg::VideoStart { .. })
        ));
        assert_eq!(rig.fake.attached.load(Ordering::SeqCst), 1);
        assert_eq!(rig.fake.detached.load(Ordering::SeqCst), 0);

        // A server that stops does not wait for anyone.
        rig.hub.video.close();
        assert_eq!(rig.fake.detached.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_rate_falls_quickly_and_climbs_slowly_between_its_limits() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut r = Rate::new(t0);
        assert_eq!(r.arrived(ms(300), t0 + ms(100)), None, "too soon to judge");
        assert_eq!(r.arrived(ms(300), t0 + ms(500)), Some(5_600_000));
        assert_eq!(r.arrived(ms(40), t0 + ms(1500)), None);
        assert_eq!(r.arrived(ms(40), t0 + ms(2600)), Some(6_440_000));
        assert_eq!(r.arrived(ms(100), t0 + ms(9000)), None, "good enough");
        let mut now = t0 + ms(9000);
        for _ in 0..40 {
            now += ms(500);
            r.arrived(ms(900), now);
        }
        assert_eq!(r.bps, Rate::MIN);
        for _ in 0..80 {
            now += ms(2500);
            r.arrived(ms(10), now);
        }
        assert_eq!(r.bps, Rate::MAX);
    }

    #[test]
    fn the_monitor_asked_for_or_the_primary_one() {
        let left = Rect::new(-1280, 0, 1280, 720);
        let monitors = [left, DESK];
        assert_eq!(choose(&monitors, None), Some(1));
        assert_eq!(choose(&monitors, Some(0)), Some(0));
        assert_eq!(choose(&monitors, Some(7)), Some(1));
        assert_eq!(choose(&[left], None), Some(0));
        assert_eq!(choose(&[], Some(0)), None);
    }
}
