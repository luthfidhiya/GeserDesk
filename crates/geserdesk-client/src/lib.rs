// SPDX-License-Identifier: GPL-3.0-or-later
//! Client-side logic for GeserDesk.
//!
//! * [`net`]    -- connect to the server and perform the handshake (M2).
//! * [`inject`] -- turn [`ServerMsg`](geserdesk_proto::ServerMsg) input events
//!   into synthesized OS input. The [`InputSink`] trait is always available;
//!   the real `enigo`-backed sink is behind the `inject` feature (M3).
//! * [`video`]  -- receive the server's screen, for a front end to show.

pub mod files;
pub mod inject;
pub mod net;
pub mod trust_store;
pub mod video;

pub use inject::{has_built_in, resolve, InputSink, NullSink, Resolved};
pub use net::{
    connect, connect_observed, connect_with_retry, connect_with_status, ClientConfig, ClientStatus,
    ClientTls, ConnectError, Connected, ReconnectPolicy, ServerTrust, DEFAULT_HANDSHAKE_TIMEOUT,
};
pub use trust_store::KnownServers;

#[cfg(feature = "inject")]
pub use inject::EnigoSink;
