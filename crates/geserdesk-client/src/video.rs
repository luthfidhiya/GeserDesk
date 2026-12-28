// SPDX-License-Identifier: GPL-3.0-or-later
//! Receive the server's screen (the wireless monitor, protocol 4.1).
//!
//! A connection of its own, beside the one that carries the keyboard and mouse. This
//! side only moves pictures: whoever shows them decodes them, and says so through
//! [`Order::Shown`], which is what lets the server send the next ones.

use std::time::Duration;

use geserdesk_proto::video::refusal;
use geserdesk_proto::{
    ClientMsg, CodecError, MessageStream, ServerMsg, Size, VideoMode, PROTOCOL_VERSION,
};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tracing::info;

use crate::net::{open_tcp, secure, ClientTls, ConnectError};

/// Making the extra monitor takes the server's Windows a few seconds, and it says
/// nothing meanwhile.
const FIRST_ANSWER: Duration = Duration::from_secs(30);
/// The server says something every few seconds even when its screen is still. Silence
/// this long is a dead link.
const SILENCE: Duration = Duration::from_secs(12);

/// Where to connect, and as whom: the same as the ordinary connection.
#[derive(Debug, Clone)]
pub struct VideoConfig {
    /// `host:port` of the server, which must be trusted already.
    pub server: String,
    /// This machine's screen name.
    pub name: String,
    pub tls: ClientTls,
    pub handshake_timeout: Duration,
}

/// What the server sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoEvent {
    /// The person at the server is choosing what to show, if anything.
    Asking,
    /// Pictures of this size follow, starting with one that stands alone.
    Start { size: Size, mode: VideoMode },
    /// One picture: H.264 Annex B.
    Frame {
        seq: u64,
        key: bool,
        /// From the capture until the server knew it was shown, of a recent picture.
        delay_ms: u32,
        data: Vec<u8>,
    },
}

/// What whoever shows the pictures says back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// This picture is on the screen.
    Shown(u64),
    /// Decoding lost its way; a picture that stands alone is needed.
    Keyframe,
}

impl From<Order> for ClientMsg {
    fn from(o: Order) -> Self {
        match o {
            Order::Shown(seq) => ClientMsg::VideoAck { seq },
            Order::Keyframe => ClientMsg::VideoKeyframe,
        }
    }
}

/// Ask for the server's screen, for a screen of `size` here, and take it until `orders` is closed (then `Ok`), or it cannot go on.
pub async fn watch(
    config: &VideoConfig,
    size: Size,
    orders: mpsc::UnboundedReceiver<Order>,
    on_event: impl FnMut(VideoEvent) + Send,
) -> Result<(), ConnectError> {
    // Never ask about a server here: that is what the ordinary connection does.
    let Some(pinned) = config.tls.trust.pinned(&config.server) else {
        return Err(ConnectError::Rejected(refusal::NOT_CONNECTED.into()));
    };
    let patience = config.handshake_timeout;
    let stream = timeout(patience, open_tcp(&config.server))
        .await
        .map_err(|_| ConnectError::HandshakeTimeout)??;
    let (secured, _) = secure(
        stream,
        &config.server,
        &config.tls.identity,
        Some(pinned),
        patience,
    )
    .await?;
    let mut ms = MessageStream::new(secured);
    let ended = receive(&mut ms, &config.name, size, orders, on_event).await;
    if ended.is_ok() {
        let _ = timeout(Duration::from_secs(2), goodbye(ms.into_inner())).await;
    }
    ended
}

/// Close properly: without it the server keeps the extra monitor for a while, in case this
/// machine comes back. Pictures still on their way are read and dropped, because closing
/// a socket with something unread in it resets the connection, goodbye and all.
async fn goodbye<S>(mut stream: S) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    stream.shutdown().await?;
    tokio::io::copy(&mut stream, &mut tokio::io::sink()).await?;
    Ok(())
}

/// The conversation, over any stream.
async fn receive<S>(
    ms: &mut MessageStream<S>,
    name: &str,
    size: Size,
    mut orders: mpsc::UnboundedReceiver<Order>,
    mut on_event: impl FnMut(VideoEvent) + Send,
) -> Result<(), ConnectError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    ms.send(&ClientMsg::VideoHello {
        version: PROTOCOL_VERSION,
        name: name.to_string(),
        size,
    })
    .await?;
    info!("asked for the server's screen");

    let mut patience = FIRST_ANSWER;
    let mut answered = false;
    loop {
        let msg = tokio::select! {
            order = orders.recv() => {
                let Some(order) = order else { return Ok(()) };
                if let Err(e) = ms.send(&ClientMsg::from(order)).await {
                    return Err(last_word(ms).await.unwrap_or(e.into()));
                }
                continue;
            }
            msg = timeout(patience, ms.recv::<ServerMsg>()) => {
                msg.map_err(|_| ConnectError::HandshakeTimeout)?
            }
        };
        let msg = match msg {
            Ok(msg) => msg,
            // A server from before this message existed does not understand it and hangs up.
            Err(CodecError::Closed | CodecError::Io(_)) if !answered => {
                return Err(ConnectError::Rejected(refusal::TOO_OLD.into()));
            }
            Err(e) => return Err(e.into()),
        };
        answered = true;
        match msg {
            ServerMsg::VideoAsking => on_event(VideoEvent::Asking),
            ServerMsg::VideoStart { size, mode } => {
                patience = SILENCE;
                on_event(VideoEvent::Start { size, mode });
            }
            ServerMsg::VideoFrame {
                seq,
                key,
                delay_ms,
                data,
            } => on_event(VideoEvent::Frame {
                seq,
                key,
                delay_ms,
                data,
            }),
            ServerMsg::KeepAlive => {
                if let Err(e) = ms.send(&ClientMsg::KeepAlive).await {
                    return Err(last_word(ms).await.unwrap_or(e.into()));
                }
            }
            ServerMsg::Rejected { reason } => return Err(ConnectError::Rejected(reason)),
            ServerMsg::Incompatible { server_version } => {
                return Err(ConnectError::Incompatible(server_version))
            }
            _ => {}
        }
    }
}

/// Why the server hung up, if it said so before nothing could be sent to it any more. Taking
/// that for a broken connection would ask again for what a person has just stopped.
async fn last_word<S>(ms: &mut MessageStream<S>) -> Option<ConnectError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let reading = async {
        loop {
            if let ServerMsg::Rejected { reason } = ms.recv().await.ok()? {
                return Some(ConnectError::Rejected(reason));
            }
        }
    };
    timeout(Duration::from_secs(1), reading).await.ok()?
}

/// Whether asking again may work in a moment, with nobody doing anything: the network
/// broke, or the server has not noticed yet that it did. What a person has to change
/// (a permission, a driver) is not worth asking for again and again.
pub fn worth_retrying(e: &ConnectError) -> bool {
    match e {
        ConnectError::Rejected(why) => why == refusal::NOT_CONNECTED || why == refusal::BUSY,
        other => !other.is_fatal(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::DuplexStream;

    const SIZE: Size = Size::new(1920, 1080);

    type Session = tokio::task::JoinHandle<Result<(), ConnectError>>;

    fn session() -> (
        MessageStream<DuplexStream>,
        mpsc::UnboundedSender<Order>,
        mpsc::UnboundedReceiver<VideoEvent>,
        Session,
    ) {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let (orders, orders_rx) = mpsc::unbounded_channel();
        let (events, events_rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let mut ms = MessageStream::new(ours);
            receive(&mut ms, "laptop", SIZE, orders_rx, move |e| {
                let _ = events.send(e);
            })
            .await
        });
        (MessageStream::new(theirs), orders, events_rx, task)
    }

    #[tokio::test]
    async fn pictures_come_in_and_answers_go_out() {
        let (mut server, orders, mut events, task) = session();
        assert!(matches!(
            server.recv::<ClientMsg>().await.unwrap(),
            ClientMsg::VideoHello { name, size: SIZE, .. } if name == "laptop"
        ));
        server.send(&ServerMsg::VideoAsking).await.unwrap();
        let mode = VideoMode::Extend;
        server
            .send(&ServerMsg::VideoStart { size: SIZE, mode })
            .await
            .unwrap();
        server
            .send(&ServerMsg::VideoFrame {
                seq: 1,
                key: true,
                delay_ms: 9,
                data: vec![1, 2, 3],
            })
            .await
            .unwrap();
        assert_eq!(events.recv().await.unwrap(), VideoEvent::Asking);
        assert_eq!(
            events.recv().await.unwrap(),
            VideoEvent::Start { size: SIZE, mode }
        );
        assert!(matches!(
            events.recv().await.unwrap(),
            VideoEvent::Frame { seq: 1, key: true, delay_ms: 9, data } if data == [1, 2, 3]
        ));

        orders.send(Order::Shown(1)).unwrap();
        orders.send(Order::Keyframe).unwrap();
        assert_eq!(
            server.recv::<ClientMsg>().await.unwrap(),
            ClientMsg::VideoAck { seq: 1 }
        );
        assert_eq!(
            server.recv::<ClientMsg>().await.unwrap(),
            ClientMsg::VideoKeyframe
        );
        server.send(&ServerMsg::KeepAlive).await.unwrap();
        assert_eq!(
            server.recv::<ClientMsg>().await.unwrap(),
            ClientMsg::KeepAlive
        );

        drop(orders); // the window closed
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_refusal_is_read_though_nothing_can_be_sent_any_more() {
        for keepalive in [true, false] {
            let (mut server, orders, _events, task) = session();
            let _ = server.recv::<ClientMsg>().await.unwrap();
            if keepalive {
                server.send(&ServerMsg::KeepAlive).await.unwrap();
            } else {
                orders.send(Order::Shown(1)).unwrap();
            }
            let reason = refusal::STOPPED.into();
            server.send(&ServerMsg::Rejected { reason }).await.unwrap();
            drop(server);
            let e = task.await.unwrap().unwrap_err();
            assert!(matches!(&e, ConnectError::Rejected(r) if r == refusal::STOPPED));
        }
    }

    #[tokio::test]
    async fn a_refusal_carries_the_servers_reason() {
        let (mut server, _orders, _events, task) = session();
        let _ = server.recv::<ClientMsg>().await.unwrap();
        server
            .send(&ServerMsg::Rejected {
                reason: refusal::NOT_ALLOWED.into(),
            })
            .await
            .unwrap();
        let e = task.await.unwrap().unwrap_err();
        assert!(matches!(&e, ConnectError::Rejected(r) if r == refusal::NOT_ALLOWED));
        assert!(!worth_retrying(&e));
    }

    #[tokio::test]
    async fn a_server_that_hangs_up_on_the_question_is_too_old() {
        let (mut server, _orders, _events, task) = session();
        let _ = server.recv::<ClientMsg>().await.unwrap();
        drop(server);
        let e = task.await.unwrap().unwrap_err();
        assert!(matches!(&e, ConnectError::Rejected(r) if r == refusal::TOO_OLD));
    }

    #[test]
    fn only_what_may_mend_itself_is_tried_again() {
        let rejected = |r: &str| ConnectError::Rejected(r.into());
        assert!(worth_retrying(&rejected(refusal::NOT_CONNECTED)));
        assert!(worth_retrying(&rejected(refusal::BUSY)));
        assert!(worth_retrying(&ConnectError::HandshakeTimeout));
        assert!(worth_retrying(&ConnectError::Codec(CodecError::Closed)));
        assert!(!worth_retrying(&rejected(refusal::NO_DRIVER)));
        assert!(!worth_retrying(&ConnectError::Incompatible(
            PROTOCOL_VERSION
        )));
    }
}
