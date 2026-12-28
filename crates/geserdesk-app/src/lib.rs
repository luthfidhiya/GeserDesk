// SPDX-License-Identifier: GPL-3.0-or-later
//! What a GeserDesk front end needs, without any GUI toolkit in it.
//!
//! * [`control`]  -- the channel controllers use to attach to a running daemon.
//! * [`daemon`]   -- the process that owns the session and serves that channel.
//! * [`session`]  -- start and stop the client or the server; the [`Status`].
//! * [`screen`]   -- receive the server's screen, for a window to show (wireless monitor).
//! * [`settings`] -- the remembered settings (`gui.toml`) and the starting config.
//! * [`log`]      -- recent log lines, kept for the screen and streamed to it.
//! * [`trust`]    -- asking the person whether to trust a server seen for the first time.
//! * [`transfer`] -- progress of a files pull, streamed to a front end.
//!
//! The desktop app is a thin shell over this crate; a different front end could
//! reuse it unchanged.

pub mod control;
pub mod daemon;
pub mod keys;
pub mod log;
pub mod received;
pub mod screen;
pub mod session;
pub mod settings;
pub mod transfer;
pub mod trust;

pub use control::{ClientOptions, Endpoint, Remote};
pub use geserdesk_server::video::{Choice, Quality, Share};
pub use geserdesk_server::{DeskSnapshot, DeskState};
/// Install and remove the driver behind the extra monitor.
pub use geserdesk_video::driver as display_driver;
pub use log::{BufferLayer, LogBuffer, LogLine};
pub use session::{Session, Status};
pub use settings::{ClientSettings, Language, Mode, ServerSettings, Settings, Theme};
pub use transfer::{TransferProgress, TransferState};
pub use trust::TrustPrompt;
