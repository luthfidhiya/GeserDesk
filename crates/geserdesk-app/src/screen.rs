// SPDX-License-Identifier: GPL-3.0-or-later
//! Showing the server's screen in a window of this machine (the wireless monitor).
//!
//! The window's own process connects, not the daemon: the pictures go straight to where
//! they are drawn, and closing the window ends it. It connects as the same machine, with
//! the same certificate, to the server the daemon's client is connected to.

use std::sync::Arc;

use geserdesk_client::video::{watch as watch_server, worth_retrying, VideoConfig};
pub use geserdesk_client::video::{Order, VideoEvent, Wish};
use geserdesk_client::{
    ClientTls, ConnectError, KnownServers, ServerTrust, DEFAULT_HANDSHAKE_TIMEOUT,
};
pub use geserdesk_proto::VideoMode;
use geserdesk_tls::{Fingerprint, Identity};
use tokio::sync::mpsc;

use crate::control::ClientOptions;
use crate::settings::{config_dir, with_default_port};

/// Why the screen is not (or no longer) shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub why: String,
    /// It may work in a moment by itself.
    pub retry: bool,
}

impl From<ConnectError> for Ended {
    fn from(e: ConnectError) -> Self {
        Self {
            retry: worth_retrying(&e),
            why: match e {
                // The server's sentence says it all.
                ConnectError::Rejected(why) => why,
                other => other.to_string(),
            },
        }
    }
}

/// Only servers the ordinary client was told to trust; this never asks.
struct Known(KnownServers);

impl ServerTrust for Known {
    fn pinned(&self, server: &str) -> Option<Fingerprint> {
        self.0.get(server)
    }

    fn confirm_new(&self, _: &str, _: &Fingerprint) -> bool {
        false
    }
}

fn config(opts: &ClientOptions) -> Result<VideoConfig, String> {
    let server = with_default_port(&opts.server);
    if server.is_empty() {
        return Err("Isi alamat server dulu (contoh 192.168.100.10).".into());
    }
    let name = opts.name.trim().to_string();
    if name.is_empty() {
        return Err("Isi nama layar komputer ini.".into());
    }
    let dir = opts
        .identity_dir
        .clone()
        .or_else(config_dir)
        .ok_or("tidak ada direktori konfigurasi pengguna")?;
    let identity = Identity::load_or_create(&dir.join("client-identity.pem"), &name)
        .map_err(|e| format!("identitas TLS: {e}"))?;
    Ok(VideoConfig {
        server,
        name,
        tls: ClientTls {
            identity: Arc::new(identity),
            trust: Arc::new(Known(KnownServers::in_dir(&dir))),
        },
        handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
    })
}

/// Show the screen of the server `opts` names until `orders` is closed, or it ends.
pub async fn watch(
    opts: &ClientOptions,
    wish: Wish,
    orders: mpsc::UnboundedReceiver<Order>,
    on_event: impl FnMut(VideoEvent) + Send,
) -> Result<(), Ended> {
    let config = config(opts).map_err(|why| Ended { why, retry: false })?;
    Ok(watch_server(&config, wish, orders, on_event).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use geserdesk_proto::video::refusal;
    use geserdesk_proto::Size;

    #[tokio::test]
    async fn a_server_never_met_is_not_even_contacted() {
        let dir = std::env::temp_dir().join(format!("geserdesk-screen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let opts = ClientOptions {
            // Nothing listens there: a try would fail in another way.
            server: "127.0.0.1:1".into(),
            name: "laptop".into(),
            identity_dir: Some(dir.clone()),
            ..ClientOptions::default()
        };
        let wish = Wish {
            mode: VideoMode::Mirror,
            monitor: None,
            size: Size::new(1920, 1080),
        };
        let (_orders, rx) = mpsc::unbounded_channel();
        let ended = watch(&opts, wish, rx, |_| {}).await.unwrap_err();
        assert_eq!(ended.why, refusal::NOT_CONNECTED);
        assert!(ended.retry);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
