// SPDX-License-Identifier: GPL-3.0-or-later
//! What a front end can read and change on a running server: the shared virtual
//! desk (which machine sits where, with its real monitors), the layout, and
//! which client certificates are trusted.
//!
//! This is pure logic with no transport. The desktop app calls it in-process;
//! nothing here knows about windows or HTTP. Writes go back into the config
//! file (comments preserved) and into the running router at once.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use geserdesk_proto::{CloseReason, Point, Rect, Size, VideoMode};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::desk::{desk_size, effective_origins, Frame, DEFAULT_SIZE};
use crate::hub::Hub;
use crate::layout::{valid_screen_name, Layout};
use crate::video::{Choice, ExtraSupport, ExtraView, Quality, Share};

/// Largest coordinate accepted, to keep arithmetic far from overflow.
const MAX_COORD: i32 = 1_000_000;

/// Smallest width or height a machine may be shrunk to on the desk.
const MIN_SIZE: i32 = 64;

/// Everything a front end needs to read and change.
pub struct DeskState {
    /// `None` when the server runs without TLS.
    tls: Option<Arc<crate::net::TlsContext>>,
    hub: Arc<Hub>,
    config_path: Option<PathBuf>,
    local: String,
    /// This machine's monitors; replaced when they change under a running server.
    local_monitors: Mutex<Vec<Rect>>,
    /// The config's screens, and any approved since (see pprove).
    layout: Mutex<Layout>,
    positions: Mutex<BTreeMap<String, Point>>,
    /// Desk sizes that differ from a machine's real one.
    sizes: Mutex<BTreeMap<String, Size>>,
    /// Last monitors seen for each screen, so a disconnected machine keeps its
    /// real shape on screen.
    known: Mutex<HashMap<String, Vec<Rect>>>,
}

/// One machine on the desk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenView {
    pub name: String,
    pub local: bool,
    pub connected: bool,
    /// The monitors are a guess: this machine has never connected.
    pub placeholder: bool,
    pub origin: Point,
    /// How much of the desk the machine covers: its monitors' real extent, or
    /// what it was stretched to.
    pub size: Size,
    pub monitors: Vec<Rect>,
    pub trusted_fingerprint: Option<String>,
    /// Turned off: nothing connects as this screen until it is turned on again.
    pub disabled: bool,
    /// What it gets when it asks to show this server's screen.
    #[serde(default)]
    pub share: Share,
    /// It asks now, and the person here must choose.
    #[serde(default)]
    pub asking: bool,
    /// What it shows now.
    #[serde(default)]
    pub watching: Option<Choice>,
}

/// A client that connected but is not trusted yet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingView {
    pub name: String,
    pub fingerprint: String,
    pub addr: String,
    /// The fingerprint this name was trusted with before, if the certificate changed.
    pub replaces: Option<String>,
    pub age_s: u64,
    /// The config does not list this name: approving it adds a screen.
    #[serde(default)]
    pub new_screen: bool,
}

/// A consistent picture of the desk for one refresh of the screen.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeskSnapshot {
    pub local: String,
    pub screens: Vec<ScreenView>,
    pub config_path: Option<String>,
    pub tls: bool,
    pub server_fingerprint: Option<String>,
    pub pending: Vec<PendingView>,
    /// Whether this system can show its screen on a client at all.
    #[serde(default)]
    pub shows_screen: bool,
    /// Whether a client can be an extra monitor of this server.
    #[serde(default)]
    pub extra_monitor: ExtraSupport,
    /// The one that is there now, which is also among the local screen's monitors.
    #[serde(default)]
    pub extra: Option<ExtraView>,
    /// How good the pictures of a wireless monitor are.
    #[serde(default)]
    pub quality: Quality,
}

/// Why a change was refused or could not be saved.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AdminError {
    #[error("layar tidak dikenal: {0}")]
    UnknownScreen(String),
    #[error("posisi {0} di luar batas")]
    OutOfRange(String),
    #[error("ukuran {0} tidak valid")]
    BadSize(String),
    #[error("layar {0} dan {1} saling tumpang tindih")]
    Overlap(String, String),
    #[error("TLS mati di server ini")]
    TlsOff,
    #[error("sidik jari tidak valid")]
    BadFingerprint,
    #[error("tidak ada permintaan itu yang menunggu (mungkin sudah kedaluwarsa; biarkan client mencoba lagi)")]
    NotPending,
    #[error("layar itu tidak punya sertifikat yang dipercayai")]
    NotTrusted,
    #[error("layar sendiri tidak bisa dinonaktifkan")]
    LocalScreen,
    #[error("{0} tidak sedang meminta atau menampilkan layar ini")]
    NotWatching(String),
    #[error("gagal menyimpan config: {0}")]
    Save(String),
}

impl DeskState {
    pub fn new(
        hub: Arc<Hub>,
        config_path: Option<PathBuf>,
        local: String,
        local_monitors: Vec<Rect>,
        layout: Layout,
        positions: BTreeMap<String, Point>,
        tls: Option<Arc<crate::net::TlsContext>>,
    ) -> Arc<Self> {
        let desk = Arc::new(Self {
            tls,
            hub,
            config_path,
            local,
            local_monitors: Mutex::new(local_monitors),
            layout: Mutex::new(layout),
            positions: Mutex::new(positions),
            sizes: Mutex::new(BTreeMap::new()),
            known: Mutex::new(HashMap::new()),
        });
        desk.hub.video.set_desk(&desk);
        desk
    }

    /// Start from the desk sizes the config holds.
    pub fn set_sizes(&self, sizes: BTreeMap<String, Size>) {
        *self.sizes.lock().unwrap() = sizes;
    }

    /// This machine's monitors changed while the server runs.
    pub fn set_local_monitors(&self, monitors: Vec<Rect>) {
        *self.local_monitors.lock().unwrap() = monitors;
    }

    /// Monitors for `name` and whether they are real (as opposed to a
    /// placeholder for a machine that has never connected).
    fn monitors_for(&self, name: &str, live: &HashMap<String, Vec<Rect>>) -> (Vec<Rect>, bool) {
        if name == self.local {
            return (self.local_monitors.lock().unwrap().clone(), true);
        }
        if let Some(m) = live.get(name) {
            self.known
                .lock()
                .unwrap()
                .insert(name.to_string(), m.clone());
            return (m.clone(), true);
        }
        if let Some(m) = self.known.lock().unwrap().get(name) {
            return (m.clone(), true);
        }
        (vec![Rect::new(0, 0, DEFAULT_SIZE.0, DEFAULT_SIZE.1)], false)
    }

    fn screens(&self) -> Vec<ScreenView> {
        let live = self.hub.snapshot();
        let layout = self.layout.lock().unwrap().clone();
        let names = layout.screens();
        let mons: HashMap<String, (Vec<Rect>, bool)> = names
            .iter()
            .map(|n| (n.clone(), self.monitors_for(n, &live)))
            .collect();
        let sizes = self.sizes.lock().unwrap().clone();
        let size_of = |n: &str| {
            mons.get(n)
                .map_or(DEFAULT_SIZE, |(m, _)| desk_size(m, sizes.get(n).copied()))
        };
        let origins = effective_origins(
            names,
            &self.local,
            &layout,
            &self.positions.lock().unwrap(),
            &size_of,
        );
        let trusted = self.tls.as_ref().map(|t| t.trust.trusted());
        names
            .iter()
            .map(|n| {
                let (monitors, known) = mons[n].clone();
                ScreenView {
                    name: n.clone(),
                    local: *n == self.local,
                    connected: *n == self.local || live.contains_key(n),
                    placeholder: !known,
                    origin: origins[n],
                    size: {
                        let (w, h) = size_of(n);
                        Size::new(w, h)
                    },
                    monitors,
                    trusted_fingerprint: trusted
                        .as_ref()
                        .and_then(|t| t.get(n).map(|f| f.to_string())),
                    disabled: self.hub.is_disabled(n),
                    share: self.hub.video.share(n),
                    asking: self.hub.video.is_asking(n),
                    watching: self.hub.video.watching(n),
                }
            })
            .collect()
    }

    /// Current monitors, origins, trust and pending approvals.
    pub fn snapshot(&self) -> DeskSnapshot {
        let layout = self.layout.lock().unwrap().clone();
        let pending = self.tls.as_ref().map_or_else(Vec::new, |t| {
            t.trust
                .pending()
                .iter()
                .map(|p| PendingView {
                    name: p.name.clone(),
                    fingerprint: p.fingerprint.to_string(),
                    addr: p.addr.clone(),
                    replaces: p.replaces.map(|r| r.to_string()),
                    age_s: p.last_seen.elapsed().as_secs(),
                    new_screen: !layout.has_screen(&p.name),
                })
                .collect()
        });
        DeskSnapshot {
            local: self.local.clone(),
            screens: self.screens(),
            config_path: self.config_path.as_ref().map(|p| p.display().to_string()),
            tls: self.tls.is_some(),
            server_fingerprint: self.tls.as_ref().map(|t| t.fingerprint.to_string()),
            pending,
            shows_screen: geserdesk_video::supported(),
            extra_monitor: self.hub.video.extra_support(),
            extra: self.hub.video.extra(),
            quality: self.hub.video.quality(),
        }
    }

    /// Validate `requested`, write it to the config file, and apply it to the
    /// running router. Returns whether it was saved to a file (a server without
    /// a config file applies the layout but cannot keep it).
    ///
    /// `resized` says, for each machine named, the desk size to stretch it to, or
    /// `None` to put it back to its real size. Machines not named keep theirs.
    pub fn apply_layout(
        &self,
        requested: &BTreeMap<String, Point>,
        resized: &BTreeMap<String, Option<Size>>,
    ) -> Result<bool, AdminError> {
        let (next, sizes) = self.validate(requested, resized)?;
        let mut saved = false;
        if let Some(path) = &self.config_path {
            write_layout(path, &next, &sizes).map_err(|e| {
                warn!(error = %e, "could not save the layout to the config file");
                AdminError::Save(e.to_string())
            })?;
            saved = true;
        }
        *self.positions.lock().unwrap() = next.clone();
        *self.sizes.lock().unwrap() = sizes.clone();
        self.hub.apply_sizes(sizes);
        self.hub.apply_positions(next);
        info!(saved, "layout updated");
        Ok(saved)
    }

    /// Validate `requested` against the current state and return the full sets
    /// of positions and of stretched sizes that should replace the stored ones.
    #[allow(clippy::type_complexity)]
    fn validate(
        &self,
        requested: &BTreeMap<String, Point>,
        resized: &BTreeMap<String, Option<Size>>,
    ) -> Result<(BTreeMap<String, Point>, BTreeMap<String, Size>), AdminError> {
        let views = self.screens();
        let mut next: BTreeMap<String, Point> =
            views.iter().map(|v| (v.name.clone(), v.origin)).collect();
        for (name, p) in requested {
            if !next.contains_key(name) {
                return Err(AdminError::UnknownScreen(name.clone()));
            }
            if p.x.abs() > MAX_COORD || p.y.abs() > MAX_COORD {
                return Err(AdminError::OutOfRange(name.clone()));
            }
            next.insert(name.clone(), *p);
        }

        let mut sizes = self.sizes.lock().unwrap().clone();
        for (name, size) in resized {
            let Some(view) = views.iter().find(|v| &v.name == name) else {
                return Err(AdminError::UnknownScreen(name.clone()));
            };
            let natural = desk_size(&view.monitors, None);
            match size {
                // Back to the real size, or no different from it: nothing to keep.
                None => {
                    sizes.remove(name);
                }
                Some(s) if (s.w, s.h) == natural => {
                    sizes.remove(name);
                }
                Some(s)
                    if s.w < MIN_SIZE || s.h < MIN_SIZE || s.w > MAX_COORD || s.h > MAX_COORD =>
                {
                    return Err(AdminError::BadSize(name.clone()));
                }
                Some(s) => {
                    sizes.insert(name.clone(), *s);
                }
            }
        }

        // No two machines may occupy the same desk pixels: the cursor would
        // have two places to go. Only machines that are connected count: the
        // others are not shown, and a stand-in for one that never connected
        // must not block a layout. Nor must one that is a monitor of this machine
        // now: the cursor goes to that monitor, which may well be in its place.
        let desk: Vec<(&str, Vec<Rect>)> = views
            .iter()
            .filter(|v| v.connected && v.watching.is_none_or(|c| c.mode != VideoMode::Extend))
            .map(|v| {
                let frame = Frame::new(
                    next[&v.name],
                    Rect::union_all(&v.monitors),
                    sizes.get(&v.name).copied(),
                );
                let moved = v.monitors.iter().map(|m| frame.desk_rect(m)).collect();
                (v.name.as_str(), moved)
            })
            .collect();
        for (i, (a, ma)) in desk.iter().enumerate() {
            for (b, mb) in &desk[i + 1..] {
                if ma.iter().any(|x| mb.iter().any(|y| intersects(x, y))) {
                    return Err(AdminError::Overlap((*a).to_string(), (*b).to_string()));
                }
            }
        }
        Ok((next, sizes))
    }

    /// Told of each client that asks to be trusted for the first time (or with a new
    /// certificate). `None` when the server runs without TLS: nobody is asked then.
    pub fn subscribe_requests(
        &self,
    ) -> Option<tokio::sync::broadcast::Receiver<crate::trust::Pending>> {
        self.tls.as_ref().map(|tls| tls.trust.subscribe_requests())
    }

    fn tls(&self) -> Result<&Arc<crate::net::TlsContext>, AdminError> {
        self.tls.as_ref().ok_or(AdminError::TlsOff)
    }

    /// Trust a client that is waiting for approval. The caller must name a
    /// pending client *and* repeat the exact fingerprint that was shown, so a
    /// front end cannot be tricked into trusting something the user never saw.
    pub fn approve(&self, name: &str, fingerprint: &str) -> Result<(), AdminError> {
        let tls = self.tls()?;
        let fp = parse_fingerprint(fingerprint)?;
        let listed = self.layout.lock().unwrap().has_screen(name);
        // A name the config does not list is a new machine asking to join: it
        // became pending only if its name was plain text, but check again, since
        // it is about to be written into the config file.
        if !listed && !valid_screen_name(name) {
            return Err(AdminError::UnknownScreen(name.to_string()));
        }
        let previous = tls.trust.trusted().get(name).copied();
        if !tls.trust.approve(name, &fp) {
            return Err(AdminError::NotPending);
        }
        if let Some(path) = &self.config_path {
            let saved = if listed {
                write_fingerprint(path, name, Some(&fp))
            } else {
                add_screen_to_config(path, name, &fp)
            };
            if let Err(e) = saved {
                // Undo, so what is trusted in memory matches what is on disk.
                tls.trust.restore(name, previous);
                warn!(error = %e, "could not save the trusted fingerprint");
                return Err(AdminError::Save(e.to_string()));
            }
        }
        if !listed {
            // On the desk from now on: no restart. With no position of its own it
            // lines up beside the screens already there; the layout editor moves it.
            self.layout.lock().unwrap().add_screen(name);
            self.hub.add_screen(name);
            info!(%name, "a new screen joined the desk");
        }
        info!(%name, fingerprint = %fp, "client approved");
        Ok(())
    }

    /// Drop a pending request without trusting it.
    pub fn dismiss(&self, name: &str, fingerprint: &str) -> Result<(), AdminError> {
        let tls = self.tls()?;
        let fp = parse_fingerprint(fingerprint)?;
        tls.trust.dismiss(name, &fp);
        Ok(())
    }

    /// Turn a client's screen off or on, and remember it in the config. Off, the client
    /// stays connected but the cursor cannot go to it and it gets no clipboard; its trust
    /// and its place in the layout stay, so turning it on again needs nothing else.
    pub fn set_disabled(&self, name: &str, disabled: bool) -> Result<(), AdminError> {
        self.known_client(name)?;
        if let Some(path) = &self.config_path {
            write_disabled(path, name, disabled).map_err(|e| AdminError::Save(e.to_string()))?;
        }
        self.hub.set_disabled(name, disabled);
        info!(%name, "screen turned {}", if disabled { "off" } else { "on" });
        Ok(())
    }

    /// Decide what a client gets when it asks to show this machine's screen, and remember
    /// it in the config. [`Share::Never`] also stops it at once.
    pub fn set_share(&self, name: &str, share: Share) -> Result<(), AdminError> {
        self.known_client(name)?;
        if let Some(path) = &self.config_path {
            write_share(path, name, share).map_err(|e| AdminError::Save(e.to_string()))?;
        }
        self.hub.video.set_share(name, share);
        info!(%name, ?share, "showing this screen");
        Ok(())
    }

    /// How good the pictures of a wireless monitor are, from now on and in the config.
    pub fn set_quality(&self, quality: Quality) -> Result<(), AdminError> {
        if let Some(path) = &self.config_path {
            crate::config::write_quality(path, quality)
                .map_err(|e| AdminError::Save(e.to_string()))?;
        }
        self.hub.video.set_quality(quality);
        info!(?quality, "the wireless monitor");
        Ok(())
    }

    /// Answer a client that asks for this machine's screen, or change what one shows:
    /// `None` is no, or stop. `remember` makes it the answer from now on.
    pub fn show_screen(
        &self,
        name: &str,
        choice: Option<Choice>,
        remember: bool,
    ) -> Result<(), AdminError> {
        self.known_client(name)?;
        if !self.hub.video.choose(name, choice) {
            return Err(AdminError::NotWatching(name.to_string()));
        }
        if remember {
            self.set_share(name, choice.map_or(Share::Never, |c| c.mode.into()))?;
        }
        Ok(())
    }

    /// Hear of every client that asks for this machine's screen and must be answered.
    pub fn subscribe_screen_asked(&self) -> tokio::sync::broadcast::Receiver<String> {
        self.hub.video.subscribe_asked()
    }

    /// Where a connected client stands, in this machine's own coordinates.
    pub fn beside_local(&self, name: &str) -> Option<Rect> {
        let views = self.screens();
        let local = views.iter().find(|v| v.local)?;
        let client = views.iter().find(|v| v.name == name && v.connected)?;
        let own = Rect::union_all(&client.monitors)?;
        Some(Rect::new(
            client.origin.x + own.x - local.origin.x,
            client.origin.y + own.y - local.origin.y,
            client.size.w,
            client.size.h,
        ))
    }

    /// A screen of the layout that is not this machine's own.
    fn known_client(&self, name: &str) -> Result<(), AdminError> {
        if name == self.local {
            return Err(AdminError::LocalScreen);
        }
        if !self.layout.lock().unwrap().has_screen(name) {
            return Err(AdminError::UnknownScreen(name.to_string()));
        }
        Ok(())
    }

    /// Stop trusting a screen's certificate. A session already running is ended
    /// (the client may knock again, and then waits for approval like a stranger).
    pub fn revoke(&self, name: &str) -> Result<(), AdminError> {
        let tls = self.tls()?;
        let old = tls.trust.revoke(name).ok_or(AdminError::NotTrusted)?;
        if let Some(path) = &self.config_path {
            if let Err(e) = write_fingerprint(path, name, None) {
                tls.trust.restore(name, Some(old));
                return Err(AdminError::Save(e.to_string()));
            }
        }
        self.hub.video.poke(); // its video ends now, not with the ordinary connection
        let was_connected = self.hub.disconnect(name, CloseReason::Reconfigured);
        info!(%name, was_connected, "trust revoked");
        Ok(())
    }
}

fn parse_fingerprint(text: &str) -> Result<geserdesk_tls::Fingerprint, AdminError> {
    text.parse().map_err(|_| AdminError::BadFingerprint)
}

fn intersects(a: &Rect, b: &Rect) -> bool {
    a.left() < b.right() && b.left() < a.right() && a.top() < b.bottom() && b.top() < a.bottom()
}

/// Edit each `[[screens]]` table of the config file in place, keeping
/// everything else (comments, ordering) as it was. `edit` gets the screen's
/// name and its table.
fn edit_screens(
    path: &Path,
    mut edit: impl FnMut(&str, &mut toml_edit::Table),
) -> anyhow::Result<()> {
    use toml_edit::DocumentMut;

    let text = std::fs::read_to_string(path)?;
    let mut doc: DocumentMut = text.parse()?;
    let screens = doc
        .get_mut("screens")
        .and_then(|i| i.as_array_of_tables_mut())
        .ok_or_else(|| anyhow::anyhow!("config has no [[screens]]"))?;
    for table in screens.iter_mut() {
        let Some(name) = table
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::to_string)
        else {
            continue;
        };
        edit(&name, table);
    }

    // Replace atomically so a crash never leaves a half-written config.
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, doc.to_string())?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Write `x`/`y` into each matching `[[screens]]` table of the config file, and
/// `w`/`h` for the screens in `sizes` (removing them from the others).
pub fn write_layout(
    path: &Path,
    positions: &BTreeMap<String, Point>,
    sizes: &BTreeMap<String, Size>,
) -> anyhow::Result<()> {
    use toml_edit::value;
    edit_screens(path, |name, table| {
        if let Some(p) = positions.get(name) {
            table["x"] = value(i64::from(p.x));
            table["y"] = value(i64::from(p.y));
        }
        match sizes.get(name) {
            Some(s) => {
                table["w"] = value(i64::from(s.w));
                table["h"] = value(i64::from(s.h));
            }
            None => {
                table.remove("w");
                table.remove("h");
            }
        }
    })
}

/// Turn the `disabled` key of `screen` in the config file on, or remove it.
pub fn write_disabled(path: &Path, screen: &str, disabled: bool) -> anyhow::Result<()> {
    write_key(path, screen, "disabled", disabled.then(|| true.into()))
}

/// Write `share_screen` of `screen` in the config file, or remove it for [`Share::Ask`].
pub fn write_share(path: &Path, screen: &str, share: Share) -> anyhow::Result<()> {
    let word = (share != Share::Ask).then(|| share.word().into());
    write_key(path, screen, "share_screen", word)
}

/// Set `key` of `screen` in the config file, or remove it.
fn write_key(
    path: &Path,
    screen: &str,
    key: &str,
    to: Option<toml_edit::Value>,
) -> anyhow::Result<()> {
    edit_screens(path, |name, table| {
        if name == screen {
            match &to {
                Some(v) => table[key] = toml_edit::value(v.clone()),
                None => {
                    table.remove(key);
                }
            }
        }
    })
}

/// Record (or, with `None`, remove) the certificate fingerprint trusted for
/// `screen` in the config file.
pub fn write_fingerprint(
    path: &Path,
    screen: &str,
    fingerprint: Option<&geserdesk_tls::Fingerprint>,
) -> anyhow::Result<()> {
    use toml_edit::value;
    edit_screens(path, |name, table| {
        if name == screen {
            match fingerprint {
                Some(fp) => table["fingerprint"] = value(fp.to_string()),
                None => {
                    table.remove("fingerprint");
                }
            }
        }
    })
}

/// Add a `[[screens]]` table for a machine approved while the server ran, with the
/// certificate fingerprint it was approved with, keeping the rest of the file as
/// it was. Refuses a name already in the file.
pub fn add_screen_to_config(
    path: &Path,
    screen: &str,
    fingerprint: &geserdesk_tls::Fingerprint,
) -> anyhow::Result<()> {
    use toml_edit::{value, ArrayOfTables, DocumentMut, Item, Table};

    let text = std::fs::read_to_string(path)?;
    let mut doc: DocumentMut = text.parse()?;
    if !doc.contains_key("screens") {
        doc.insert("screens", Item::ArrayOfTables(ArrayOfTables::new()));
    }
    let screens = doc
        .get_mut("screens")
        .and_then(|i| i.as_array_of_tables_mut())
        .ok_or_else(|| anyhow::anyhow!("`screens` in the config is not a list of tables"))?;
    if screens
        .iter()
        .any(|t| t.get("name").and_then(|v| v.as_str()) == Some(screen))
    {
        anyhow::bail!("the config already has a screen named {screen:?}");
    }
    let mut table = Table::new();
    table["name"] = value(screen);
    table["fingerprint"] = value(fingerprint.to_string());
    screens.push(table);

    // Replace atomically so a crash never leaves a half-written config.
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, doc.to_string())?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    fn state_with(config: Option<PathBuf>) -> Arc<DeskState> {
        let layout = Layout::new(vec!["linux-pc".into(), "win".into()]);
        DeskState::new(
            Hub::new(),
            config,
            "linux-pc".into(),
            vec![Rect::new(0, 0, 1920, 1080)],
            layout,
            BTreeMap::new(),
            None,
        )
    }

    fn req(positions: &[(&str, i32, i32)]) -> BTreeMap<String, Point> {
        positions
            .iter()
            .map(|(n, x, y)| (n.to_string(), Point::new(*x, *y)))
            .collect()
    }

    fn none() -> BTreeMap<String, Option<Size>> {
        BTreeMap::new()
    }

    fn stretch(name: &str, w: i32, h: i32) -> BTreeMap<String, Option<Size>> {
        BTreeMap::from([(name.to_string(), Some(Size::new(w, h)))])
    }

    fn temp_file(name: &str, content: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("geserdesk-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("config.toml");
        std::fs::write(&p, content).unwrap();
        p
    }

    fn read_config(path: &Path) -> crate::config::Config {
        crate::config::Config::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn unconnected_screens_get_a_placeholder_and_are_marked() {
        let st = state_with(None);
        let snap = st.snapshot();
        assert_eq!(snap.screens[0].name, "linux-pc");
        assert!(snap.screens[0].connected);
        assert_eq!(snap.screens[1].name, "win");
        assert!(!snap.screens[1].connected);
        assert!(snap.screens[1].placeholder);
        // Unpositioned screens line up to the right.
        assert_eq!(snap.screens[1].origin.x, 1920);
        assert!(!snap.tls);
    }

    #[test]
    fn this_machines_monitors_follow_a_change_and_the_screens_beside_it_move_over() {
        let st = state_with(None);
        assert_eq!(st.snapshot().screens[0].monitors.len(), 1);
        assert_eq!(st.snapshot().screens[1].origin.x, 1920);

        // A second, wider monitor is plugged in to the right.
        st.set_local_monitors(vec![
            Rect::new(0, 0, 1920, 1080),
            Rect::new(1920, 0, 2560, 1440),
        ]);
        let snap = st.snapshot();
        assert_eq!(snap.screens[0].monitors.len(), 2);
        assert!(snap.screens[0].connected);
        assert_eq!(
            snap.screens[1].origin.x, 4480,
            "an unpositioned screen lines up after the whole of this one"
        );
    }

    #[test]
    fn a_connected_client_shows_its_real_monitors() {
        let st = state_with(None);
        let _reg = st
            .hub
            .register(
                "win",
                vec![Rect::new(0, 0, 1280, 1024), Rect::new(1280, 0, 1280, 1024)],
            )
            .unwrap();
        let win = &st.snapshot().screens[1];
        assert!(win.connected);
        assert!(!win.placeholder);
        assert_eq!(win.monitors.len(), 2);
    }

    #[test]
    fn disconnected_screens_keep_their_last_seen_shape() {
        let st = state_with(None);
        drop(
            st.hub
                .register("win", vec![Rect::new(0, 0, 800, 600)])
                .unwrap(),
        );
        st.snapshot(); // observed while connected
        let reg = st
            .hub
            .register("win", vec![Rect::new(0, 0, 800, 600)])
            .unwrap();
        st.snapshot();
        drop(reg);
        let win = &st.snapshot().screens[1];
        assert!(!win.connected);
        assert_eq!(win.monitors[0].w, 800);
    }

    #[test]
    fn validation_accepts_touching_and_rejects_overlap() {
        let st = state_with(None);
        let _win = st
            .hub
            .register("win", vec![Rect::new(0, 0, 1920, 1080)])
            .unwrap();
        let (ok, _) = st.validate(&req(&[("win", 1920, 200)]), &none()).unwrap();
        assert_eq!(ok["win"], Point::new(1920, 200));
        assert_eq!(
            st.validate(&req(&[("win", 1000, 0)]), &none()).unwrap_err(),
            AdminError::Overlap("linux-pc".into(), "win".into())
        );
    }

    #[test]
    fn validation_rejects_unknown_screens_and_huge_values() {
        let st = state_with(None);
        assert_eq!(
            st.validate(&req(&[("ghost", 0, 0)]), &none()).unwrap_err(),
            AdminError::UnknownScreen("ghost".into())
        );
        assert_eq!(
            st.validate(&req(&[("win", 2_000_000, 0)]), &none())
                .unwrap_err(),
            AdminError::OutOfRange("win".into())
        );
    }

    #[test]
    fn writing_positions_keeps_comments_and_other_settings() {
        let path = temp_file(
            "write",
            "# my setup\n[server]\nlisten = \"0.0.0.0:24810\"  # keep me\n\n[[screens]]\nname = \"linux-pc\"\n\n[[screens]]\nname = \"win\"\n",
        );
        let mut p = BTreeMap::new();
        p.insert("linux-pc".to_string(), Point::new(0, 0));
        p.insert("win".to_string(), Point::new(1920, -150));
        write_layout(&path, &p, &BTreeMap::new()).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my setup"));
        assert!(text.contains("# keep me"));
        let cfg = crate::config::Config::parse(&text).unwrap();
        assert_eq!(cfg.positions["win"], Point::new(1920, -150));
        assert_eq!(cfg.listen.port(), 24810);
    }

    #[tokio::test]
    async fn a_saved_layout_reaches_the_file_and_the_router_and_a_bad_one_changes_nothing() {
        let path = temp_file(
            "layout",
            "[[screens]]\nname = \"linux-pc\"\n\n[[screens]]\nname = \"win\"\n",
        );
        let st = state_with(Some(path.clone()));
        let mut events = st.hub.take_events().unwrap();
        let _win = st
            .hub
            .register("win", vec![Rect::new(0, 0, 1920, 1080)])
            .unwrap();

        let saved = st
            .apply_layout(&req(&[("win", 1920, 100)]), &none())
            .unwrap();
        assert!(saved);
        assert_eq!(read_config(&path).positions["win"], Point::new(1920, 100));
        // Skip the connection event from registering "win"; the layout follows.
        let positions = loop {
            match events.recv().await {
                Some(crate::hub::HubEvent::Positions(p)) => break p,
                Some(_) => continue,
                None => panic!("the hub closed before the layout arrived"),
            }
        };
        assert_eq!(positions["win"], Point::new(1920, 100));
        assert_eq!(st.snapshot().screens[1].origin, Point::new(1920, 100));

        // An overlapping layout is refused and leaves the file alone.
        assert_eq!(
            st.apply_layout(&req(&[("win", 10, 10)]), &none())
                .unwrap_err(),
            AdminError::Overlap("linux-pc".into(), "win".into())
        );
        assert_eq!(read_config(&path).positions["win"], Point::new(1920, 100));
    }

    #[test]
    fn a_stretched_size_is_validated_saved_applied_and_resettable() {
        let path = temp_file(
            "stretch",
            "[[screens]]\nname = \"linux-pc\"\n\n[[screens]]\nname = \"win\"\n",
        );
        let st = state_with(Some(path.clone()));
        let _win = st
            .hub
            .register("win", vec![Rect::new(0, 0, 1920, 1080)])
            .unwrap();
        let at = req(&[("win", 1920, 0)]);

        // Absurd sizes and unknown screens are refused.
        assert_eq!(
            st.validate(&at, &stretch("win", 10, 2160)).unwrap_err(),
            AdminError::BadSize("win".into())
        );
        assert_eq!(
            st.validate(&at, &stretch("ghost", 1920, 2160)).unwrap_err(),
            AdminError::UnknownScreen("ghost".into())
        );
        // Stretched, it would reach back over the server's own screen.
        assert!(matches!(
            st.validate(&req(&[("win", 1000, 0)]), &stretch("win", 1920, 2160)),
            Err(AdminError::Overlap(..))
        ));

        st.apply_layout(&at, &stretch("win", 1920, 2160)).unwrap();
        assert_eq!(read_config(&path).sizes["win"], Size::new(1920, 2160));
        let win = &st.snapshot().screens[1];
        assert_eq!(win.size, Size::new(1920, 2160));
        assert_eq!(win.monitors[0].h, 1080, "its real monitors are untouched");

        // Machines not named keep their size.
        st.apply_layout(&at, &none()).unwrap();
        assert_eq!(read_config(&path).sizes["win"], Size::new(1920, 2160));

        // Reset: the size leaves the file and the snapshot.
        let reset = BTreeMap::from([("win".to_string(), None)]);
        st.apply_layout(&at, &reset).unwrap();
        assert!(read_config(&path).sizes.is_empty());
        assert_eq!(st.snapshot().screens[1].size, Size::new(1920, 1080));

        // Setting it to its real size is the same as no size at all.
        st.apply_layout(&at, &stretch("win", 1920, 1080)).unwrap();
        assert!(read_config(&path).sizes.is_empty());
    }

    #[test]
    fn a_machine_that_is_not_connected_never_blocks_a_layout() {
        let st = state_with(None);
        // "win" has not connected, so a layout over its stand-in is accepted.
        assert!(st.validate(&req(&[("win", 100, 100)]), &none()).is_ok());
    }

    #[test]
    fn without_a_config_file_the_layout_applies_but_is_not_saved() {
        let st = state_with(None);
        assert!(!st.apply_layout(&req(&[("win", 1920, 0)]), &none()).unwrap());
    }

    #[test]
    fn trust_changes_need_tls() {
        let st = state_with(None);
        assert_eq!(st.approve("win", "x").unwrap_err(), AdminError::TlsOff);
        assert_eq!(st.revoke("win").unwrap_err(), AdminError::TlsOff);
    }

    /// A desk with TLS whose config lists only `linux-pc`.
    fn desk_with_tls(name: &str) -> (Arc<DeskState>, PathBuf, Arc<crate::net::TlsContext>) {
        use geserdesk_tls::Identity;
        let path = temp_file(
            name,
            "# kept\n[server]\nscreen = \"linux-pc\"\n\n[[screens]]\nname = \"linux-pc\"\n",
        );
        let id = Identity::generate("server").unwrap();
        let ctx = crate::net::TlsContext::from_identity(&id, BTreeMap::new()).unwrap();
        let st = DeskState::new(
            Hub::new(),
            Some(path.clone()),
            "linux-pc".into(),
            vec![Rect::new(0, 0, 1920, 1080)],
            Layout::new(vec!["linux-pc".into()]),
            BTreeMap::new(),
            Some(Arc::clone(&ctx)),
        );
        (st, path, ctx)
    }

    fn some_fingerprint() -> geserdesk_tls::Fingerprint {
        geserdesk_tls::Identity::generate("client")
            .unwrap()
            .fingerprint()
    }

    #[tokio::test]
    async fn approving_a_machine_the_config_does_not_list_puts_it_on_the_desk_and_in_the_file() {
        let (st, path, ctx) = desk_with_tls("newscreen");
        let mut events = st.hub.take_events().unwrap();
        let fp = some_fingerprint();
        ctx.trust
            .note_pending("akhyar-utc", fp, "192.168.100.10:40000");

        let pending = &st.snapshot().pending;
        assert_eq!(pending.len(), 1);
        assert!(pending[0].new_screen);
        assert_eq!(st.snapshot().screens.len(), 1);

        st.approve("akhyar-utc", &fp.to_string()).unwrap();

        // On the desk, trusted, beside the screen that was there, no position of its own.
        let snap = st.snapshot();
        assert_eq!(snap.screens.len(), 2);
        let new = &snap.screens[1];
        assert_eq!(new.name, "akhyar-utc");
        assert_eq!(new.trusted_fingerprint, Some(fp.to_string()));
        assert_eq!(new.origin.x, 1920, "lines up to the right of linux-pc");
        assert!(snap.pending.is_empty());
        assert_eq!(st.hub.added_screens(), vec!["akhyar-utc".to_string()]);

        // In the file, with the certificate it was approved with, the rest kept.
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# kept"), "{text}");
        let cfg = read_config(&path);
        assert!(cfg.layout.has_screen("akhyar-utc"));
        assert_eq!(cfg.trusted["akhyar-utc"], fp);

        // And the router is told, so it needs no restart either.
        let name = loop {
            match events.recv().await {
                Some(crate::hub::HubEvent::ScreenAdded(n)) => break n,
                Some(_) => continue,
                None => panic!("the hub closed before the router was told"),
            }
        };
        assert_eq!(name, "akhyar-utc");
    }

    #[test]
    fn a_listed_screen_is_approved_as_before_and_adds_nothing() {
        let (st, path, ctx) = desk_with_tls("listedscreen");
        let fp = some_fingerprint();
        ctx.trust.note_pending("linux-pc", fp, "127.0.0.1:1");
        assert!(!st.snapshot().pending[0].new_screen);
        st.approve("linux-pc", &fp.to_string()).unwrap();
        assert_eq!(st.snapshot().screens.len(), 1);
        assert!(st.hub.added_screens().is_empty());
        assert_eq!(read_config(&path).trusted["linux-pc"], fp);
    }

    #[test]
    fn a_name_that_is_not_plain_text_is_never_written_into_the_config() {
        let (st, path, ctx) = desk_with_tls("badname");
        let before = std::fs::read_to_string(&path).unwrap();
        let fp = some_fingerprint();
        // The handshake keeps such a name out of the list; this is the second lock.
        ctx.trust
            .note_pending("evil\"\nname = \"x", fp, "127.0.0.1:1");
        assert_eq!(
            st.approve("evil\"\nname = \"x", &fp.to_string())
                .unwrap_err(),
            AdminError::UnknownScreen("evil\"\nname = \"x".into())
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        assert!(
            ctx.trust.trusted().is_empty(),
            "and it was not trusted either"
        );
        assert_eq!(st.snapshot().screens.len(), 1);
    }

    #[test]
    fn if_the_file_cannot_be_written_the_screen_is_not_added_or_trusted() {
        let (st, path, ctx) = desk_with_tls("cannotsave");
        let fp = some_fingerprint();
        ctx.trust.note_pending("akhyar-utc", fp, "127.0.0.1:1");
        std::fs::remove_file(&path).unwrap(); // nothing to edit, so the save fails
        let err = st.approve("akhyar-utc", &fp.to_string()).unwrap_err();
        assert!(matches!(err, AdminError::Save(_)), "{err:?}");
        assert!(
            ctx.trust.trusted().is_empty(),
            "what is trusted matches the file"
        );
        assert_eq!(st.snapshot().screens.len(), 1);
        assert!(st.hub.added_screens().is_empty());
    }

    #[test]
    fn adding_a_screen_to_the_file_keeps_comments_and_refuses_a_name_twice() {
        let path = temp_file(
            "addscreen",
            "# top\n[server]\nscreen = \"a\"\n\n# the first\n[[screens]]\nname = \"a\"\nx = 5\n",
        );
        let fp = some_fingerprint();
        add_screen_to_config(&path, "b", &fp).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# top") && text.contains("# the first") && text.contains("x = 5"));
        let cfg = read_config(&path);
        assert_eq!(cfg.layout.screens(), ["a".to_string(), "b".to_string()]);
        assert_eq!(cfg.trusted["b"], fp);
        assert!(add_screen_to_config(&path, "b", &fp).is_err());
        assert!(add_screen_to_config(&path, "a", &fp).is_err());
    }
    #[test]
    fn trust_approves_only_what_is_pending_and_persists_it() {
        use geserdesk_tls::Identity;

        let path = temp_file(
            "trust",
            "[[screens]]\nname = \"linux-pc\"\n\n[[screens]]\nname = \"win\"\n",
        );
        let id = Identity::generate("server").unwrap();
        let ctx = crate::net::TlsContext::from_identity(&id, BTreeMap::new()).unwrap();
        let hub = Hub::new();
        let st = DeskState::new(
            Arc::clone(&hub),
            Some(path.clone()),
            "linux-pc".into(),
            vec![Rect::new(0, 0, 1920, 1080)],
            Layout::new(vec!["linux-pc".into(), "win".into()]),
            BTreeMap::new(),
            Some(Arc::clone(&ctx)),
        );
        let client_fp = Identity::generate("client").unwrap().fingerprint();

        // The server's own fingerprint is offered for the user to compare.
        let snap = st.snapshot();
        assert!(snap.tls);
        assert_eq!(snap.server_fingerprint, Some(id.fingerprint().to_string()));

        // Nothing pending: approval is refused, and nothing is written.
        assert_eq!(
            st.approve("win", &client_fp.to_string()).unwrap_err(),
            AdminError::NotPending
        );
        assert!(!std::fs::read_to_string(&path)
            .unwrap()
            .contains("fingerprint"));

        // A malformed fingerprint is refused.
        assert_eq!(
            st.approve("win", "nope").unwrap_err(),
            AdminError::BadFingerprint
        );

        // Pending, but the wrong fingerprint: refused.
        ctx.trust.note_pending("win", client_fp, "10.0.0.2:5000");
        let other = Identity::generate("other").unwrap().fingerprint();
        assert_eq!(
            st.approve("win", &other.to_string()).unwrap_err(),
            AdminError::NotPending
        );
        assert_eq!(st.snapshot().pending.len(), 1);

        // Pending with the exact fingerprint: trusted and written to the file.
        st.approve("win", &client_fp.to_string()).unwrap();
        assert_eq!(read_config(&path).trusted["win"], client_fp);
        assert_eq!(
            ctx.trust.check("win", &client_fp),
            crate::trust::Verdict::Trusted
        );
        assert_eq!(
            st.snapshot().screens[1].trusted_fingerprint,
            Some(client_fp.to_string())
        );

        // Revoking removes it from memory and from the file, and ends a session that is running.
        let mut session = hub
            .register("win", vec![Rect::new(0, 0, 1920, 1080)])
            .unwrap();
        st.revoke("win").unwrap();
        assert_eq!(
            session.outbox.try_recv().unwrap(),
            geserdesk_proto::ServerMsg::Close(CloseReason::Reconfigured)
        );
        assert!(read_config(&path).trusted.is_empty());
        assert_eq!(
            ctx.trust.check("win", &client_fp),
            crate::trust::Verdict::Unknown
        );
        assert_eq!(st.revoke("win").unwrap_err(), AdminError::NotTrusted);
    }

    #[test]
    fn turning_a_screen_off_writes_it_down_and_keeps_it_connected_and_in_place() {
        let fp = some_fingerprint();
        let path = temp_file(
            "disable",
            &format!(
                "[[screens]]
name = \"linux-pc\"

[[screens]]
name = \"win\"
fingerprint = \"{fp}\"
"
            ),
        );
        let hub = Hub::new();
        let st = DeskState::new(
            Arc::clone(&hub),
            Some(path.clone()),
            "linux-pc".into(),
            vec![Rect::new(0, 0, 1920, 1080)],
            Layout::new(vec!["linux-pc".into(), "win".into()]),
            BTreeMap::new(),
            None,
        );
        let mut events = hub.take_events().unwrap();
        let session = hub
            .register("win", vec![Rect::new(0, 0, 1920, 1080)])
            .unwrap();
        assert!(matches!(
            events.try_recv().unwrap(),
            crate::hub::HubEvent::Connected { .. }
        ));

        // The server's own screen, and a name nobody has, are refused.
        assert_eq!(
            st.set_disabled("linux-pc", true),
            Err(AdminError::LocalScreen)
        );
        assert_eq!(
            st.set_disabled("nobody", true),
            Err(AdminError::UnknownScreen("nobody".into()))
        );

        st.set_disabled("win", true).unwrap();
        assert!(hub.is_disabled("win"));
        assert!(read_config(&path).disabled.contains("win"));
        // The router is told it went away, but the session is still there.
        assert_eq!(
            events.try_recv().unwrap(),
            crate::hub::HubEvent::Disconnected("win".into())
        );
        assert!(hub.contains("win"));
        // It is still on the desk, marked off, and what was written beside the flag is kept.
        let win = st
            .snapshot()
            .screens
            .into_iter()
            .find(|s| s.name == "win")
            .unwrap();
        assert!(win.disabled);
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("fingerprint"));

        st.set_disabled("win", false).unwrap();
        assert!(!hub.is_disabled("win"));
        assert!(read_config(&path).disabled.is_empty());
        assert!(matches!(
            events.try_recv().unwrap(),
            crate::hub::HubEvent::Connected { .. }
        ));
        drop(session);
    }

    #[test]
    fn what_a_client_gets_is_kept_in_the_config_and_one_that_asks_is_answered() {
        let path = temp_file(
            "share",
            "[[screens]]\nname = \"linux-pc\"\n[[screens]]\nname = \"win\"\n",
        );
        let st = state_with(Some(path.clone()));
        let kept = || read_config(&path).share_screen.get("win").copied();
        st.set_share("win", Share::Extend).unwrap();
        assert_eq!(kept(), Some(Share::Extend));
        st.set_share("win", Share::Ask).unwrap();
        assert_eq!(kept(), None, "asking is what happens unless said");
        assert_eq!(
            st.set_share("linux-pc", Share::Extend),
            Err(AdminError::LocalScreen)
        );
        // Nobody asks: the answer is not kept for later either.
        let mirror = Choice {
            mode: VideoMode::Mirror,
            monitor: None,
        };
        assert_eq!(
            st.show_screen("win", Some(mirror), true),
            Err(AdminError::NotWatching("win".into()))
        );
        assert_eq!(kept(), None);

        st.set_quality(Quality::Max).unwrap();
        assert_eq!(read_config(&path).wireless_quality, Quality::Max);
        assert_eq!(st.snapshot().quality, Quality::Max);
    }

    #[test]
    fn where_a_client_stands_is_told_in_this_machines_coordinates() {
        let st = state_with(None);
        assert_eq!(st.beside_local("win"), None, "not connected");
        let _session = st.hub.register("win", vec![Rect::new(0, 0, 1280, 720)]);
        let at = req(&[("linux-pc", 5000, 720), ("win", 5000 - 1280, 800)]);
        st.apply_layout(&at, &none()).unwrap();
        assert_eq!(
            st.beside_local("win"),
            Some(Rect::new(-1280, 80, 1280, 720))
        );
    }
}
