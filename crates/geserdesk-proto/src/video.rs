// SPDX-License-Identifier: GPL-3.0-or-later
//! The wireless monitor (protocol 4.1).
//!
//! The picture travels on a connection of its own, to the same port and with the same
//! certificates, so a large picture never holds up a key or a mouse move. Its first
//! message is [`crate::ClientMsg::VideoHello`] where an ordinary one starts with
//! `Hello`.

use serde::{Deserialize, Serialize};

use crate::version::Version;

/// The first version that knows these messages.
pub const VIDEO_SINCE: Version = Version { major: 4, minor: 1 };

/// What a client shows; chosen at the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoMode {
    /// A copy of one of the server's monitors.
    Mirror,
    /// A new monitor of the server's own, that exists only here.
    Extend,
}

/// Why the server does not share its screen: the texts of
/// [`crate::ServerMsg::Rejected`] on a video connection, which a front end translates.
pub mod refusal {
    pub const NOT_ALLOWED: &str = "the server does not let this computer see its screen";
    pub const DENIED: &str = "the person at the server said no";
    pub const NO_ANSWER: &str = "nobody answered at the server";
    pub const STOPPED: &str = "stopped from the server";
    pub const NOT_CONNECTED: &str = "connect this computer to the server first";
    pub const NOT_TRUSTED: &str = "the server does not trust this computer";
    pub const NO_TLS: &str = "the server runs without encryption, so it does not share its screen";
    pub const BUSY: &str = "this computer already shows the server's screen";
    pub const NO_DRIVER: &str = "the server has no virtual display driver";
    pub const EXTENDED: &str = "another computer is already the server's extra monitor";
    pub const UNSUPPORTED: &str = "the server's system cannot share its screen yet";
    /// Said by the client itself: a 4.0 server only closes the connection.
    pub const TOO_OLD: &str = "the server's GeserDesk is too old to share its screen";
    pub const FAILED: &str = "the server could not capture its screen";
}
