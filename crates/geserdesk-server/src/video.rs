// SPDX-License-Identifier: GPL-3.0-or-later
//! Showing this machine's screen on a client: a copy of a monitor, or a monitor of its
//! own.
//!
//! Each viewer has a connection to itself (see [`geserdesk_proto::video`]) and a thread
//! that captures and encodes. Three rules keep it responsive:
//!
//! * at most [`MAX_IN_FLIGHT`] pictures are on their way at once. While they are, the
//!   screen may change as it likes: the next picture sent is the newest, never a queue;
//! * the bitrate follows how long pictures take to arrive ([`Rate`]), up to what the
//!   person chose ([`Quality`]);
//! * a screen that stops changing is sent a few more times, so what had to be coarse
//!   while it moved becomes sharp.
//!
//! The client only asks. What it shows, a copy or a monitor of its own, is chosen here,
//! by the person at this machine or by what they chose before ([`Share`]), because
//! seeing a screen gives away more than sharing a keyboard. It must be trusted and
//! connected as well, and all of it is checked again whenever any of it changes.
//!
//! A client is either a monitor or a machine the cursor goes to, never both: while it
//! shows the screen the router does not know it.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, Weak};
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
use tokio::sync::{broadcast, mpsc, watch};
use tracing::{debug, info, warn};

use crate::admin::DeskState;
use crate::hub::Hub;
use crate::net::{TlsContext, KEEPALIVE_INTERVAL, KEEPALIVE_MISSES};
use crate::trust::Verdict;

/// Pictures sent and not yet on the client's screen.
const MAX_IN_FLIGHT: u32 = 3;
/// A still screen is sent this many more times, this far apart.
const REFINEMENTS: u32 = 6;
const REFINE_EVERY: Duration = Duration::from_millis(120);
/// A picture that cannot be handed to the network in this time: the client is gone.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// After a connection breaks, everything stays as it was this long for its client to come
/// back, so the windows on an extra monitor are not thrown about by a moment without
/// Wi-Fi.
const GRACE: Duration = Duration::from_secs(6);
/// How long a client that was refused has to hang up.
const HANG_UP: Duration = Duration::from_secs(1);
/// How long a question to the person here stays open.
const ASK_FOR: Duration = Duration::from_secs(120);
/// Windows putting the extra monitor back this often in a minute means to: leave it.
const TAKE_OFF_TRIES: usize = 3;
/// A monitor that changes (a new resolution) is gone for a moment.
const REOPEN_TRIES: u32 = 10;
const REOPEN_EVERY: Duration = Duration::from_millis(400);

/// What the session needs of this machine; tests bring their own.
pub trait Screens: Send + Sync {
    fn monitors(&self) -> Vec<Rect>;
    /// Called on the thread that will use the source.
    fn open(&self, settings: Settings) -> Result<Box<dyn VideoSource>, VideoError>;
    fn extra_support(&self) -> Support;
    /// A new monitor, near where the computer it is on stands.
    fn attach_extra(
        &self,
        size: Size,
        near: Option<Rect>,
    ) -> Result<Box<dyn ExtraMonitor>, VideoError>;
    /// Take off the driver's monitor that Windows put on the desktop by itself. True when
    /// it was there.
    fn take_off_unused(&self) -> bool;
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

/// Where it is noted who has the extra monitor on the desktop (see [`virtual_display::recover`]).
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

    fn attach_extra(
        &self,
        size: Size,
        near: Option<Rect>,
    ) -> Result<Box<dyn ExtraMonitor>, VideoError> {
        let extra = VirtualDisplay::attach(size, &self.monitors(), near, &memory())?;
        Ok(Box::new(extra))
    }

    fn take_off_unused(&self) -> bool {
        KEEPS_CLEAR.load(Ordering::Relaxed) && virtual_display::take_off_unused()
    }
}

/// This is the program that looks after the desktop, and not a test that runs a server on
/// somebody's computer.
static KEEPS_CLEAR: AtomicBool = AtomicBool::new(false);

/// Take off an extra monitor that nobody sees: a server which died left it on the desktop,
/// or Windows put it there. From now on servers here also do the latter as they run.
pub fn recover_extra_monitor() {
    KEEPS_CLEAR.store(true, Ordering::Relaxed);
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

/// What a client that asks for the screen gets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Share {
    /// The person here is asked.
    #[default]
    Ask,
    Extend,
    Mirror,
    Never,
}

impl Share {
    /// As the config has it.
    pub const fn word(self) -> &'static str {
        match self {
            Share::Ask => "ask",
            Share::Extend => "extend",
            Share::Mirror => "mirror",
            Share::Never => "never",
        }
    }
}

impl From<VideoMode> for Share {
    fn from(mode: VideoMode) -> Self {
        match mode {
            VideoMode::Extend => Share::Extend,
            VideoMode::Mirror => Share::Mirror,
        }
    }
}

/// How much work and network the pictures may take, for all clients.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    Saver,
    #[default]
    Balanced,
    Max,
}

/// What a [`Quality`] comes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Limits {
    /// Pictures a second, at most.
    fps: u32,
    /// Bits a second: to begin with, and at most.
    start: u32,
    max: u32,
}

impl Quality {
    /// As the config has it.
    pub const fn word(self) -> &'static str {
        match self {
            Quality::Saver => "saver",
            Quality::Balanced => "balanced",
            Quality::Max => "max",
        }
    }

    const fn limits(self) -> Limits {
        let (fps, start, max) = match self {
            Quality::Saver => (30, 4_000_000, 8_000_000),
            Quality::Balanced => (30, 8_000_000, 20_000_000),
            Quality::Max => (60, 20_000_000, 50_000_000),
        };
        Limits { fps, start, max }
    }
}

/// What a client shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub mode: VideoMode,
    /// For a copy: which of this machine's monitors, `None` for the primary one.
    #[serde(default)]
    pub monitor: Option<u32>,
}

/// The extra monitor on the desktop now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtraView {
    /// The client that shows it.
    pub client: String,
    pub place: Rect,
}

struct Extra {
    owner: String,
    size: Size,
    monitor: Box<dyn ExtraMonitor>,
    /// A session shows it now.
    shown: bool,
}

/// How far a visit has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Asking,
    Showing(Choice),
    /// The person here said no, or stop.
    Refused,
}

/// A client that has the screen, or asks for it, or lost its connection a moment ago.
struct Visit {
    stage: Stage,
    here: bool,
    /// New for every arrival and departure, so a timer started for one departure does
    /// nothing after a return.
    turn: u64,
}

/// Who may see this machine's screen, and who does.
pub struct VideoDesk {
    screens: Mutex<Arc<dyn Screens>>,
    shares: Mutex<HashMap<String, Share>>,
    quality: Mutex<Quality>,
    visits: Mutex<HashMap<String, Visit>>,
    turns: AtomicU64,
    extra: Mutex<Option<Extra>>,
    /// When one that nobody used was taken off, in the last minute.
    taken_off: Mutex<Vec<Instant>>,
    /// Knows where each client stands; there is none in some tests.
    desk: Mutex<Weak<DeskState>>,
    /// The server stopped: no monitor is made any more.
    closed: Mutex<bool>,
    /// Goes up when anything that decides who sees what has changed.
    changed: watch::Sender<u64>,
    /// Names of clients the person here must answer.
    asked: broadcast::Sender<String>,
}

impl Default for VideoDesk {
    fn default() -> Self {
        Self {
            screens: Mutex::new(Arc::new(RealScreens)),
            shares: Mutex::default(),
            quality: Mutex::default(),
            visits: Mutex::default(),
            turns: AtomicU64::new(0),
            extra: Mutex::new(None),
            taken_off: Mutex::default(),
            desk: Mutex::new(Weak::new()),
            closed: Mutex::new(false),
            changed: watch::channel(0).0,
            asked: broadcast::channel(16).0,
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

    pub fn set_desk(&self, desk: &Arc<DeskState>) {
        *self.desk.lock().unwrap() = Arc::downgrade(desk);
    }

    fn desk(&self) -> Option<Arc<DeskState>> {
        self.desk.lock().unwrap().upgrade()
    }

    /// What the config says each client gets.
    pub fn load_shares(&self, shares: impl IntoIterator<Item = (String, Share)>) {
        *self.shares.lock().unwrap() = shares.into_iter().collect();
        self.poke();
    }

    /// What `name` gets when it asks. One that has the screen keeps it, except that
    /// [`Share::Never`] takes it away at once.
    pub fn set_share(&self, name: &str, share: Share) {
        self.shares.lock().unwrap().insert(name.to_string(), share);
        self.poke();
    }

    pub fn share(&self, name: &str) -> Share {
        self.shares
            .lock()
            .unwrap()
            .get(name)
            .copied()
            .unwrap_or_default()
    }

    pub fn quality(&self) -> Quality {
        *self.quality.lock().unwrap()
    }

    /// Also for the pictures being sent now.
    pub fn set_quality(&self, quality: Quality) {
        *self.quality.lock().unwrap() = quality;
        self.poke();
    }

    fn stage(&self, name: &str) -> Option<Stage> {
        let visits = self.visits.lock().unwrap();
        visits.get(name).filter(|v| v.here).map(|v| v.stage)
    }

    /// What `name` is being shown now.
    pub fn watching(&self, name: &str) -> Option<Choice> {
        match self.stage(name) {
            Some(Stage::Showing(choice)) => Some(choice),
            _ => None,
        }
    }

    /// Whether `name` waits for the person here to choose.
    pub fn is_asking(&self, name: &str) -> bool {
        self.stage(name) == Some(Stage::Asking)
    }

    /// Hear of every client that starts to wait.
    pub fn subscribe_asked(&self) -> broadcast::Receiver<String> {
        self.asked.subscribe()
    }

    /// The person chose: what `name` shows from now on, or `None` for nothing (any more).
    /// False when it neither asks nor shows anything.
    pub fn choose(&self, name: &str, choice: Option<Choice>) -> bool {
        let stage = choice.map_or(Stage::Refused, Stage::Showing);
        if !self.set_stage(name, stage) {
            return false;
        }
        self.poke();
        true
    }

    fn set_stage(&self, name: &str, stage: Stage) -> bool {
        let mut visits = self.visits.lock().unwrap();
        let visit = visits.get_mut(name).filter(|v| v.here);
        visit.map(|v| v.stage = stage).is_some()
    }

    pub fn extra_support(&self) -> ExtraSupport {
        match self.screens().extra_support() {
            Support::Ready => ExtraSupport::Ready,
            Support::NoDriver => ExtraSupport::NoDriver,
            Support::Unsupported => ExtraSupport::Unsupported,
        }
    }

    /// Make every session look again at whether, and how, it goes on.
    pub fn poke(&self) {
        self.changed.send_modify(|n| *n += 1);
    }

    /// The server is stopping: the extra monitor goes now, not when its time is up.
    pub fn close(&self) {
        *self.closed.lock().unwrap() = true;
        let extra = self.extra.lock().unwrap().take();
        drop(extra);
    }

    /// The extra monitor on the desktop, if there is one.
    pub fn extra(&self) -> Option<ExtraView> {
        let slot = self.extra.lock().unwrap();
        slot.as_ref().and_then(|e| {
            Some(ExtraView {
                client: e.owner.clone(),
                place: e.monitor.place()?,
            })
        })
    }

    fn turn(&self) -> u64 {
        self.turns.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Have the extra monitor there for `name`: the one it left a moment ago, or a new
    /// one. Changing the desktop takes a while, so not for an async thread.
    fn take_extra(&self, name: &str, size: Size) -> Result<(), &'static str> {
        // Before the lock: the desk asks this very thing when it lists its screens.
        let near = self.desk().and_then(|d| d.beside_local(name));
        let mut slot = self.extra.lock().unwrap();
        if let Some(extra) = slot.as_mut() {
            if extra.shown && extra.owner != name {
                return Err(refusal::EXTENDED);
            }
            if extra.owner == name && extra.size == size && extra.monitor.place().is_some() {
                extra.shown = true;
                return Ok(());
            }
        }
        drop(slot.take());
        if *self.closed.lock().unwrap() {
            return Err(refusal::FAILED);
        }
        let monitor = self.screens().attach_extra(size, near).map_err(|e| {
            warn!(error = %e, "no extra monitor");
            refusal_for(&e)
        })?;
        *slot = Some(Extra {
            owner: name.to_string(),
            size,
            monitor,
            shown: true,
        });
        Ok(())
    }

    /// The session showing it ended, or shows something else now.
    fn leave_extra(&self, name: &str) {
        if let Some(extra) = self.extra.lock().unwrap().as_mut() {
            if extra.owner == name {
                extra.shown = false;
            }
        }
    }

    /// The monitors changed, or the server starts: Windows may have put the extra monitor on
    /// the desktop with nobody to see it. True when it had. Not for an async thread.
    pub fn clear_unused(&self) -> bool {
        let slot = self.extra.lock().unwrap(); // held, so none is made meanwhile
        if slot.is_some() {
            return false;
        }
        let mut before = self.taken_off.lock().unwrap();
        before.retain(|t| t.elapsed() < Duration::from_secs(60));
        if before.len() >= TAKE_OFF_TRIES {
            warn!("Windows keeps putting the extra monitor on the desktop; leaving it there");
            return false;
        }
        let there = self.screens().take_off_unused();
        if there {
            before.push(Instant::now());
        }
        there
    }

    /// Take the monitor `name` left off the desktop, unless it is back at it.
    fn drop_extra(&self, name: &str) -> bool {
        let mut slot = self.extra.lock().unwrap();
        let left = slot.as_ref().is_some_and(|e| e.owner == name && !e.shown);
        if left {
            *slot = None;
        }
        left
    }
}

/// This machine's monitors are others now; tell everything that goes by them.
fn monitors_changed(hub: &Hub) {
    let monitors = hub.video.screens().monitors();
    if let Some(desk) = hub.video.desk() {
        desk.set_local_monitors(monitors.clone());
    }
    hub.apply_local_monitors(monitors);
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
    max: u32,
    changed: Instant,
}

impl Rate {
    const MIN: u32 = 1_000_000;
    const LATE: Duration = Duration::from_millis(140);
    const EASY: Duration = Duration::from_millis(70);

    fn new(limits: Limits, now: Instant) -> Self {
        Self {
            bps: limits.start,
            max: limits.max,
            changed: now,
        }
    }

    /// A picture took `delay`; the new rate if it should change.
    fn arrived(&mut self, delay: Duration, now: Instant) -> Option<u32> {
        let since = now.duration_since(self.changed);
        let next = if delay > Self::LATE && since > Duration::from_millis(400) {
            (self.bps / 10 * 7).max(Self::MIN)
        } else if delay < Self::EASY && since > Duration::from_secs(2) {
            (self.bps / 100 * 115).min(self.max)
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

/// Holds a client's place in the desk; what it set up is undone when it goes, however
/// the session ends.
struct Viewer {
    hub: Arc<Hub>,
    name: String,
    /// The size of its screen.
    max: Size,
    /// The number of the last picture sent.
    seq: u64,
    /// The connection broke rather than being closed: the client may be right back.
    broken: bool,
}

impl Viewer {
    /// `None` when the client has a session already. One back in time finds what it was
    /// shown.
    fn enter(hub: &Arc<Hub>, name: &str, max: Size) -> Option<Self> {
        let mut visits = hub.video.visits.lock().unwrap();
        let before = visits.get(name);
        if before.is_some_and(|v| v.here) {
            return None;
        }
        let visit = Visit {
            stage: match before {
                Some(v) if matches!(v.stage, Stage::Showing(_)) => v.stage,
                _ => Stage::Asking,
            },
            here: true,
            turn: hub.video.turn(),
        };
        visits.insert(name.to_string(), visit);
        Some(Self {
            hub: Arc::clone(hub),
            name: name.to_string(),
            max,
            seq: 0,
            broken: false,
        })
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        let turn = {
            let mut visits = self.hub.video.visits.lock().unwrap();
            let Some(visit) = visits.get_mut(&self.name) else {
                return;
            };
            if visit.stage != Stage::Asking {
                info!(name = %self.name, "no longer sharing the screen");
            }
            visit.here = false;
            visit.turn = self.hub.video.turn();
            if !self.broken {
                visit.stage = Stage::Asking;
            }
            visit.turn
        };
        self.hub.video.leave_extra(&self.name);
        let wait = if self.broken { GRACE } else { Duration::ZERO };
        let (hub, name) = (Arc::clone(&self.hub), self.name.clone());
        // Not a task: one could be dropped with the runtime, and the monitor stay.
        std::thread::spawn(move || {
            std::thread::sleep(wait);
            leave(&hub, &name, turn);
        });
    }
}

/// `name` stopped being a monitor and did not come back: it is a machine the cursor goes
/// to again.
fn leave(hub: &Hub, name: &str, turn: u64) {
    {
        let mut visits = hub.video.visits.lock().unwrap();
        if !visits.get(name).is_some_and(|v| v.turn == turn) {
            return;
        }
        visits.remove(name);
    }
    if hub.video.drop_extra(name) {
        monitors_changed(hub);
    }
    hub.set_paused(name, false);
    // It came back meanwhile, and had paused it already.
    if hub.video.watching(name).is_some() {
        hub.set_paused(name, true);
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
    Start(Size),
    Picture { picture: Encoded, began: Instant },
    Failed(VideoError),
}

/// What it should capture.
#[derive(Clone, Copy)]
struct Wanted {
    choice: Choice,
    max: Size,
    limits: Limits,
}

/// The monitor to capture among `monitors`: the one chosen, else the primary (the one
/// at the origin), else the first.
fn pick(monitors: &[Rect], wanted: Option<u32>) -> Option<Rect> {
    let primary = || monitors.iter().find(|m| (m.x, m.y) == (0, 0));
    wanted
        .and_then(|i| monitors.get(i as usize))
        .or_else(primary)
        .or(monitors.first())
        .copied()
}

fn open_source(hub: &Hub, wanted: Wanted, bps: u32) -> Result<Box<dyn VideoSource>, VideoError> {
    let screens = hub.video.screens();
    let monitors = screens.monitors();
    let monitor = match wanted.choice.mode {
        VideoMode::Mirror => pick(&monitors, wanted.choice.monitor),
        VideoMode::Extend => {
            let place = hub.video.extra().ok_or(VideoError::Lost)?.place;
            monitors.contains(&place).then_some(place)
        }
    }
    .ok_or(VideoError::NoMonitor)?;
    screens.open(Settings {
        monitor,
        max: wanted.max,
        bits_per_second: bps,
        fps: wanted.limits.fps,
    })
}

/// The capture thread: until `orders` or `reports` is dropped, or it cannot go on.
fn capture(
    hub: &Hub,
    wanted: Wanted,
    orders: &std_mpsc::Receiver<Order>,
    reports: &mpsc::UnboundedSender<Report>,
) {
    let mut credits = MAX_IN_FLIGHT;
    let mut bps = wanted.limits.start;
    let mut failures = 0;
    loop {
        let mut source = match open_source(hub, wanted, bps) {
            Ok(source) => source,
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
        if reports.send(Report::Start(source.size())).is_err() {
            return;
        }
        match pump(
            source.as_mut(),
            Duration::from_secs(1) / wanted.limits.fps,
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

/// Send pictures of an open source, on average no closer together than `gap`. `None` when nobody wants them any more.
fn pump(
    source: &mut dyn VideoSource,
    gap: Duration,
    credits: &mut u32,
    bps: &mut u32,
    failures: &mut u32,
    orders: &std_mpsc::Receiver<Order>,
    reports: &mpsc::UnboundedSender<Report>,
) -> Option<VideoError> {
    // When the last picture was due rather than when it was made: one that is a little late
    // does not put off all the ones after it.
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
        last = if began.duration_since(last) < 2 * gap {
            last + gap
        } else {
            began
        };
    }
}

/// The first message of a video connection.
pub(crate) struct VideoRequest {
    pub version: Version,
    pub name: String,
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
    if hub.video.share(name) == Share::Never || hub.is_disabled(name) {
        return Some(refusal::NOT_ALLOWED);
    }
    (!hub.contains(name)).then_some(refusal::NOT_CONNECTED)
}

/// Tell the client why, and let it be the one to hang up: closing with something from it
/// unread resets the connection, and the reason is lost with it.
async fn reject<S>(ms: &mut MessageStream<S>, reason: &str) -> anyhow::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    ms.send(&ServerMsg::Rejected {
        reason: reason.to_string(),
    })
    .await?;
    let _ = tokio::time::timeout(HANG_UP, async {
        while ms.recv::<ClientMsg>().await.is_ok() {}
    })
    .await;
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

/// How a part of the conversation ended, when it did not break.
enum Next {
    /// The person here chose this.
    Show(Choice),
    /// The client is told why it gets nothing (any more).
    Refuse(&'static str),
    /// The client closed the connection.
    Bye,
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
    let check = || refused(&hub, tls.as_deref(), fp.as_ref(), &name);
    if let Some(why) = check() {
        info!(%name, why, "not sharing the screen");
        return reject(ms, why).await;
    }
    // A client may say anything; past this no screen is real.
    let max = Size::new(size.w.clamp(320, 7680), size.h.clamp(240, 4320));
    let Some(mut viewer) = Viewer::enter(&hub, &name, max) else {
        return reject(ms, refusal::BUSY).await;
    };

    let remembered = match hub.video.share(&name) {
        Share::Extend => Some(VideoMode::Extend),
        Share::Mirror => Some(VideoMode::Mirror),
        Share::Ask | Share::Never => None,
    };
    let mut next = if let Some(choice) = hub.video.watching(&name) {
        Ok(Next::Show(choice)) // it is back after a moment
    } else if let Some(mode) = remembered {
        Ok(Next::Show(Choice {
            mode,
            monitor: None,
        }))
    } else {
        ask(ms, &hub, &name, &mut changed, &check).await
    };
    loop {
        next = match next {
            Ok(Next::Show(choice)) => {
                hub.video.set_stage(&name, Stage::Showing(choice));
                match prepare(&hub, &name, choice, max).await? {
                    Ok(()) => show(ms, &mut viewer, choice, &mut changed, &check).await,
                    Err(why) => Ok(Next::Refuse(why)),
                }
            }
            Ok(Next::Refuse(why)) => {
                info!(%name, why, "not sharing the screen (any more)");
                viewer.broken = why == refusal::NOT_CONNECTED;
                drop(viewer); // the cursor may go there again, whatever the client does
                return reject(ms, why).await;
            }
            Ok(Next::Bye) => return Ok(()),
            Err(e) => {
                viewer.broken = true;
                return Err(e);
            }
        };
    }
}

/// Ask the person here, and wait for what they choose.
async fn ask<S>(
    ms: &mut MessageStream<S>,
    hub: &Hub,
    name: &str,
    changed: &mut watch::Receiver<u64>,
    check: &(dyn Fn() -> Option<&'static str> + Send + Sync),
) -> anyhow::Result<Next>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    info!(%name, "asks for this machine's screen; waiting for the person here to choose");
    let _ = hub.video.asked.send(name.to_string()); // nobody may be listening
    ms.send(&ServerMsg::VideoAsking).await?;
    let mut keepalive = Keepalive::new();
    let too_late = tokio::time::sleep(ASK_FOR);
    tokio::pin!(too_late);
    loop {
        tokio::select! {
            () = &mut too_late => return Ok(Next::Refuse(refusal::NO_ANSWER)),
            _ = changed.changed() => {
                if let Some(why) = check() {
                    return Ok(Next::Refuse(why));
                }
                match hub.video.stage(name) {
                    Some(Stage::Showing(choice)) => return Ok(Next::Show(choice)),
                    Some(Stage::Refused) => return Ok(Next::Refuse(refusal::DENIED)),
                    Some(Stage::Asking) | None => {}
                }
            }
            alive = keepalive.tick() => {
                alive?;
                match ms.send(&ServerMsg::KeepAlive).await {
                    Ok(()) => {}
                    // It gave up just now.
                    Err(_) if said_goodbye(ms).await => return Ok(Next::Bye),
                    Err(e) => return Err(e.into()),
                }
            }
            msg = ms.recv::<ClientMsg>() => match msg {
                Ok(_) => keepalive.heard(),
                Err(CodecError::Closed) => return Ok(Next::Bye),
                Err(e) => return Err(e.into()),
            },
        }
    }
}

/// Make this machine ready to show `choice` on `name`. The inner error is what the client
/// is told.
async fn prepare(
    hub: &Arc<Hub>,
    name: &str,
    choice: Choice,
    max: Size,
) -> anyhow::Result<Result<(), &'static str>> {
    // Before the desktop changes, so the cursor is never on both sides of it.
    hub.set_paused(name, true);
    let (h, n) = (Arc::clone(hub), name.to_string());
    let ready = tokio::task::spawn_blocking(move || {
        if choice.mode == VideoMode::Mirror {
            h.video.leave_extra(&n);
            if h.video.drop_extra(&n) {
                monitors_changed(&h);
            }
            return Ok(());
        }
        h.video.take_extra(&n, max)?;
        // The session was dropped while the desktop was changing.
        if h.video.watching(&n).is_none() {
            h.video.leave_extra(&n);
            h.video.drop_extra(&n);
        }
        monitors_changed(&h);
        Ok(())
    })
    .await?;
    Ok(ready)
}

/// Counts the keep-alives a client leaves unanswered.
struct Keepalive {
    ticker: tokio::time::Interval,
    missed: u32,
}

impl Keepalive {
    fn new() -> Self {
        let mut ticker = tokio::time::interval(KEEPALIVE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Self { ticker, missed: 0 }
    }

    /// Time to send one, or an error when the client is gone.
    async fn tick(&mut self) -> anyhow::Result<()> {
        self.ticker.tick().await;
        self.missed += 1;
        anyhow::ensure!(
            self.missed <= KEEPALIVE_MISSES,
            "the video client missed {KEEPALIVE_MISSES} keep-alives"
        );
        Ok(())
    }

    fn heard(&mut self) {
        self.missed = 0;
    }
}

/// Send pictures of `choice` until something else is to be shown, or nothing.
async fn show<S>(
    ms: &mut MessageStream<S>,
    viewer: &mut Viewer,
    choice: Choice,
    changed: &mut watch::Receiver<u64>,
    check: &(dyn Fn() -> Option<&'static str> + Send + Sync),
) -> anyhow::Result<Next>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (hub, name) = (Arc::clone(&viewer.hub), viewer.name.clone());
    let quality = hub.video.quality();
    info!(%name, ?choice, ?quality, "sharing the screen");
    let (orders, orders_rx) = std_mpsc::channel();
    let (reports_tx, mut reports) = mpsc::unbounded_channel();
    let wanted = Wanted {
        choice,
        max: viewer.max,
        limits: quality.limits(),
    };
    let for_thread = Arc::clone(&hub);
    std::thread::Builder::new()
        .name("geserdesk-video".into())
        .spawn(move || capture(&for_thread, wanted, &orders_rx, &reports_tx))?;

    let mut on_the_way: VecDeque<(u64, Instant)> = VecDeque::new();
    let mut delay = Duration::ZERO;
    let mut rate = Rate::new(quality.limits(), Instant::now());
    let mut keepalive = Keepalive::new();
    // What changed while this was being made ready must not be missed.
    changed.mark_changed();

    loop {
        let out = tokio::select! {
            report = reports.recv() => match report {
                Some(Report::Start(size)) => ServerMsg::VideoStart { size, mode: choice.mode },
                Some(Report::Picture { picture, began }) => {
                    viewer.seq += 1;
                    let seq = viewer.seq;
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
                    return Ok(Next::Refuse(refusal_for(&e)));
                }
                None => return Ok(Next::Refuse(refusal::FAILED)),
            },
            _ = changed.changed() => {
                if let Some(why) = check() {
                    return Ok(Next::Refuse(why));
                }
                match hub.video.stage(&name) {
                    Some(Stage::Showing(now)) if now != choice => return Ok(Next::Show(now)),
                    Some(Stage::Refused) => return Ok(Next::Refuse(refusal::STOPPED)),
                    // The same again, made the new way.
                    _ if hub.video.quality() != quality => return Ok(Next::Show(choice)),
                    _ => continue,
                }
            }
            alive = keepalive.tick() => {
                alive?;
                ServerMsg::KeepAlive
            }
            msg = ms.recv::<ClientMsg>() => {
                keepalive.heard();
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
                    Err(CodecError::Closed) => return Ok(Next::Bye),
                    Err(e) => return Err(e.into()),
                }
                continue;
            }
        };
        match tokio::time::timeout(SEND_TIMEOUT, ms.send(&out)).await {
            Ok(Ok(())) => {}
            // It said goodbye while this was on its way out.
            Ok(Err(_)) if said_goodbye(ms).await => return Ok(Next::Bye),
            Ok(Err(e)) => return Err(e.into()),
            Err(_) => anyhow::bail!("the video client takes no more data"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::{HubEvent, Registration};
    use geserdesk_tls::Identity;
    use std::sync::atomic::AtomicU32;
    use tokio::io::DuplexStream;
    use tokio::task::JoinHandle;

    const DESK: Rect = Rect::new(0, 0, 1920, 1080);
    const EXTRA: Rect = Rect::new(1920, 0, 1280, 720);

    /// Screens made of numbers: the picture is the number of the last change.
    #[derive(Default)]
    struct Fake {
        shown: AtomicU32,
        attached: AtomicU32,
        /// Where the last extra monitor was to be near.
        near: Mutex<Option<Rect>>,
        detached: Arc<AtomicU32>,
        keys_asked: Arc<AtomicU32>,
        /// Of the last source opened: pictures and bits a second.
        opened: Mutex<(u32, u32)>,
        /// Windows has put the extra monitor on the desktop.
        stray: AtomicBool,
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
            *self.0.opened.lock().unwrap() = (s.fps, s.bits_per_second);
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
        fn attach_extra(
            &self,
            _: Size,
            near: Option<Rect>,
        ) -> Result<Box<dyn ExtraMonitor>, VideoError> {
            *self.0.near.lock().unwrap() = near;
            self.0.attached.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(FakeExtra(Arc::clone(&self.0.detached))))
        }
        fn take_off_unused(&self) -> bool {
            self.0.stray.swap(false, Ordering::SeqCst)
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

    const MIRROR: Choice = Choice {
        mode: VideoMode::Mirror,
        monitor: None,
    };
    const EXTEND: Choice = Choice {
        mode: VideoMode::Extend,
        monitor: None,
    };

    impl Rig {
        /// A server with "tv" trusted and connected; `share` is what it gets.
        fn new(share: Share) -> Self {
            let server = Identity::generate("s").unwrap();
            let fp = Identity::generate("c").unwrap().fingerprint();
            let trusted = [("tv".to_string(), fp)].into_iter().collect();
            let tls = TlsContext::from_identity(&server, trusted).unwrap();
            let hub = Hub::new();
            let fake = Arc::new(Fake::default());
            hub.video
                .set_screens(Arc::new(FakeScreens(Arc::clone(&fake))));
            hub.video.set_share("tv", share);
            let client = hub.register("tv", vec![DESK]);
            Self {
                hub,
                tls,
                fp,
                fake,
                client,
            }
        }

        fn watch_as(&self, fp: Fingerprint, tls: bool) -> Session {
            self.watch_through(1 << 20, fp, tls)
        }

        /// Over a connection that holds `room` bytes nobody has read yet.
        fn watch_through(&self, room: usize, fp: Fingerprint, tls: bool) -> Session {
            let (a, b) = tokio::io::duplex(room);
            let request = VideoRequest {
                version: PROTOCOL_VERSION,
                name: "tv".into(),
                size: Size::new(1280, 720),
            };
            let hub = Arc::clone(&self.hub);
            let tls = tls.then(|| Arc::clone(&self.tls));
            let task = tokio::spawn(async move {
                serve(&mut MessageStream::new(b), request, Some(fp), hub, tls).await
            });
            (MessageStream::new(a), task)
        }

        fn watch(&self) -> Session {
            self.watch_as(self.fp, true)
        }
    }

    /// The next message that is not a keep-alive, or `None` if none comes for a while.
    async fn next(ms: &mut MessageStream<DuplexStream>) -> Option<ServerMsg> {
        loop {
            let got = tokio::time::timeout(Duration::from_millis(600), ms.recv()).await;
            match got.ok()?.ok()? {
                ServerMsg::KeepAlive => ms.send(&ClientMsg::KeepAlive).await.ok()?,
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

    /// Why a session that was going on ended.
    async fn refused_in(ms: &mut MessageStream<DuplexStream>) -> String {
        loop {
            match next(ms).await {
                Some(ServerMsg::VideoFrame { .. }) => {} // was already on its way
                Some(ServerMsg::Rejected { reason }) => return reason,
                other => panic!("{other:?}"),
            }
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
    async fn only_a_trusted_and_connected_client_that_is_not_barred_sees_the_screen() {
        let mut rig = Rig::new(Share::Mirror);
        let stranger = Identity::generate("x").unwrap().fingerprint();

        assert_eq!(
            refusal_of(rig.watch_as(stranger, true)).await,
            refusal::NOT_TRUSTED
        );
        assert!(
            rig.tls.trust.pending().is_empty(),
            "a stranger asking for video is not offered for approval"
        );
        assert_eq!(
            refusal_of(rig.watch_as(rig.fp, false)).await,
            refusal::NO_TLS
        );
        rig.hub.video.set_share("tv", Share::Never);
        assert_eq!(refusal_of(rig.watch()).await, refusal::NOT_ALLOWED);
        rig.hub.video.set_share("tv", Share::Mirror);
        rig.hub.set_disabled("tv", true);
        assert_eq!(refusal_of(rig.watch()).await, refusal::NOT_ALLOWED);
        rig.hub.set_disabled("tv", false);
        rig.client = None;
        assert_eq!(refusal_of(rig.watch()).await, refusal::NOT_CONNECTED);
        assert_eq!(rig.hub.video.watching("tv"), None);
    }

    /// Whether the router may send the cursor there, by what it was told.
    fn cursor_may_go(events: &mut mpsc::UnboundedReceiver<HubEvent>, before: bool) -> bool {
        let mut may = before;
        while let Ok(e) = events.try_recv() {
            match e {
                HubEvent::Connected { .. } => may = true,
                HubEvent::Disconnected(_) => may = false,
                _ => {}
            }
        }
        may
    }

    #[tokio::test]
    async fn the_person_here_chooses_and_nothing_is_shown_before() {
        let rig = Rig::new(Share::Ask);
        let mut asked = rig.hub.video.subscribe_asked();
        let mut events = rig.hub.take_events().unwrap();
        let (mut ms, task) = rig.watch();
        assert_eq!(next(&mut ms).await, Some(ServerMsg::VideoAsking));
        assert_eq!(asked.recv().await.unwrap(), "tv");
        assert!(rig.hub.video.is_asking("tv"));
        assert_eq!(rig.hub.video.watching("tv"), None);
        assert_eq!(next(&mut ms).await, None, "something came without a choice");
        assert!(cursor_may_go(&mut events, true), "it is no monitor yet");

        assert!(rig.hub.video.choose("tv", Some(MIRROR)));
        assert!(matches!(
            next(&mut ms).await,
            Some(ServerMsg::VideoStart {
                mode: VideoMode::Mirror,
                ..
            })
        ));
        assert_eq!(rig.hub.video.watching("tv"), Some(MIRROR));
        assert!(
            !cursor_may_go(&mut events, true),
            "a copy takes the cursor too"
        );

        // Stopped here, not there.
        assert!(rig.hub.video.choose("tv", None));
        assert_eq!(refused_in(&mut ms).await, refusal::STOPPED);
        task.await.unwrap().unwrap();
        let mut may = false;
        until("the cursor may go there again", || {
            may = cursor_may_go(&mut events, may);
            may
        })
        .await;
        assert!(
            !rig.hub.video.choose("tv", Some(MIRROR)),
            "nobody to show it to"
        );
    }

    #[tokio::test]
    async fn no_is_an_answer_and_the_next_question_is_asked_again() {
        let rig = Rig::new(Share::Ask);
        for _ in 0..2 {
            let (mut ms, task) = rig.watch();
            assert_eq!(next(&mut ms).await, Some(ServerMsg::VideoAsking));
            assert!(rig.hub.video.choose("tv", None));
            assert_eq!(refused_in(&mut ms).await, refusal::DENIED);
            task.await.unwrap().unwrap();
        }
        // The client gave up before anybody answered.
        let (mut ms, task) = rig.watch();
        assert_eq!(next(&mut ms).await, Some(ServerMsg::VideoAsking));
        drop(ms);
        task.await.unwrap().unwrap();
        assert!(!rig.hub.video.is_asking("tv"));
        assert_eq!(rig.fake.attached.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn an_extra_monitor_is_taken_off_only_while_nobody_uses_it() {
        let rig = Rig::new(Share::Extend);
        let (video, stray) = (&rig.hub.video, &rig.fake.stray);
        assert!(!video.clear_unused(), "there is none");
        let (mut ms, _task) = rig.watch();
        next(&mut ms).await.unwrap();
        stray.store(true, Ordering::SeqCst);
        assert!(!video.clear_unused(), "a client is using it");
        assert!(stray.load(Ordering::SeqCst));
        drop(ms);
        until("the client's own goes", || video.extra().is_none()).await;
        // Windows insists: it gets its way in the end.
        for _ in 0..TAKE_OFF_TRIES {
            stray.store(true, Ordering::SeqCst);
            assert!(video.clear_unused());
        }
        stray.store(true, Ordering::SeqCst);
        assert!(!video.clear_unused());
    }

    #[tokio::test]
    async fn the_quality_can_be_changed_while_it_is_shown() {
        let rig = Rig::new(Share::Extend);
        let (mut ms, _task) = rig.watch();
        for (quality, opened) in [
            (Quality::Balanced, (30, 8_000_000)),
            (Quality::Max, (60, 20_000_000)),
            (Quality::Saver, (30, 4_000_000)),
        ] {
            rig.hub.video.set_quality(quality);
            loop {
                match next(&mut ms).await {
                    Some(ServerMsg::VideoFrame { .. }) => {} // of the way it was
                    Some(ServerMsg::VideoStart { .. }) => break,
                    other => panic!("{other:?}"),
                }
            }
            assert_eq!(*rig.fake.opened.lock().unwrap(), opened);
        }
        assert_eq!(rig.fake.attached.load(Ordering::SeqCst), 1);
        assert_eq!(rig.fake.detached.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn pictures_come_as_often_as_the_quality_says() {
        let fake = Arc::new(Fake::default());
        let mut source = FakeSource {
            fake: Arc::clone(&fake),
            size: Size::new(DESK.w, DESK.h),
            sent: None,
            key: true,
        };
        let (orders, orders_rx) = std_mpsc::channel();
        let (reports, mut pictures) = mpsc::unbounded_channel();
        let gap = Duration::from_secs(1) / Quality::Max.limits().fps;
        let worker = std::thread::spawn(move || {
            pump(
                &mut source,
                gap,
                &mut 3,
                &mut 0,
                &mut 0,
                &orders_rx,
                &reports,
            );
        });
        // A screen that never stands still, and a client that answers at once.
        let (began, mut n) = (Instant::now(), 0);
        while began.elapsed() < Duration::from_millis(1000) {
            fake.shown.fetch_add(1, Ordering::SeqCst);
            while pictures.try_recv().is_ok() {
                n += 1;
                orders.send(Order::Credit(1)).unwrap();
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(orders);
        worker.join().unwrap();
        // A busy machine may make fewer; never more.
        assert!((40..=62).contains(&n), "{n} pictures in a second");
    }

    #[tokio::test]
    async fn what_is_shown_can_be_changed_while_it_is_shown() {
        let rig = Rig::new(Share::Mirror);
        let (mut ms, _task) = rig.watch();
        for (choice, size) in [
            (None, (1920, 1080)),
            (Some(EXTEND), (1280, 720)),
            (
                Some(Choice {
                    monitor: Some(1),
                    ..MIRROR
                }),
                (1280, 720),
            ),
        ] {
            if choice.is_some() {
                assert!(rig.hub.video.choose("tv", choice));
            }
            let mode = choice.unwrap_or(MIRROR).mode;
            let start = ServerMsg::VideoStart {
                size: Size::new(size.0, size.1),
                mode,
            };
            loop {
                match next(&mut ms).await {
                    Some(ServerMsg::VideoFrame { .. }) => {} // of what was shown before
                    other => break assert_eq!(other.as_ref(), Some(&start)),
                }
            }
            let (seq, key, _) = frame(&mut ms).await.unwrap();
            assert!(key, "a new picture starts with a key frame");
            ms.send(&ClientMsg::VideoAck { seq }).await.unwrap();
        }
        assert_eq!(rig.fake.attached.load(Ordering::SeqCst), 1);
        assert_eq!(rig.fake.detached.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_client_that_does_not_answer_gets_three_pictures_and_then_the_newest() {
        let rig = Rig::new(Share::Mirror);
        let (mut ms, _task) = rig.watch();
        assert_eq!(
            next(&mut ms).await,
            Some(ServerMsg::VideoStart {
                size: Size::new(1920, 1080),
                mode: VideoMode::Mirror,
            })
        );
        assert_eq!(rig.hub.video.watching("tv"), Some(MIRROR));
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
        let rig = Rig::new(Share::Mirror);
        let (mut ms, _task) = rig.watch();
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
            let rig = Rig::new(Share::Mirror);
            let (mut ms, task) = rig.watch();
            next(&mut ms).await.unwrap();
            frame(&mut ms).await.unwrap();
            let why = if revoke {
                rig.tls.trust.revoke("tv").unwrap();
                rig.hub.video.poke();
                refusal::NOT_TRUSTED
            } else {
                rig.hub.video.set_share("tv", Share::Never);
                refusal::NOT_ALLOWED
            };
            assert_eq!(refused_in(&mut ms).await, why);
            task.await.unwrap().unwrap();
            assert_eq!(rig.hub.video.watching("tv"), None);
        }
    }

    #[tokio::test]
    async fn an_extra_monitor_keeps_the_cursor_off_the_client_while_it_is_one() {
        let rig = Rig::new(Share::Extend);
        let mut events = rig.hub.take_events().unwrap();
        assert!(matches!(events.try_recv(), Ok(HubEvent::Connected { .. })));
        let (mut ms, task) = rig.watch();
        match next(&mut ms).await {
            Some(ServerMsg::VideoStart { size, mode }) => {
                assert_eq!((size, mode), (Size::new(1280, 720), VideoMode::Extend));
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
        let extra = rig.hub.video.extra().unwrap();
        assert_eq!((extra.client.as_str(), extra.place), ("tv", EXTRA));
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
        let rig = Rig::new(Share::Extend);
        // Too little room for even the first message, so the server is stuck sending it.
        let (ms, task) = rig.watch_through(4, rig.fp, true);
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
        let mut rig = Rig::new(Share::Extend);
        let (mut ms, task) = rig.watch();
        next(&mut ms).await.unwrap();
        rig.client = None; // its Wi-Fi went, and both connections with it
        task.await.unwrap().unwrap();
        rig.client = rig.hub.register("tv", vec![DESK]);
        let (mut ms, _task) = rig.watch();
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
        let limits = Quality::Balanced.limits();
        let mut r = Rate::new(limits, t0);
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
        assert_eq!(r.bps, limits.max);
    }

    #[test]
    fn the_monitor_chosen_or_the_primary_one() {
        let left = Rect::new(-1280, 0, 1280, 720);
        let monitors = [left, DESK];
        assert_eq!(pick(&monitors, None), Some(DESK));
        assert_eq!(pick(&monitors, Some(0)), Some(left));
        assert_eq!(pick(&monitors, Some(7)), Some(DESK));
        assert_eq!(pick(&[left], None), Some(left));
        assert_eq!(pick(&[], Some(0)), None);
    }
}
