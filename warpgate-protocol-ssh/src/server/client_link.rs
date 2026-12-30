use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Result, anyhow};
use russh::server::{Handle, Msg};
use russh::{ChannelId, ChannelWriteHalf};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::task::AbortOnDropHandle;
use tracing::warn;

use crate::OutputPermit;

/// How long a teardown waits for the write queues to drain — i.e. for each
/// channel's close to have been *sent* — before giving up on them, and how long
/// a reading client then gets to receive what was sent.
const DISCONNECT_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the session's last message gets ahead of the connection-level
/// disconnect. A client that reads both in one batch acts on the disconnect
/// and exits without printing the message.
const DISCONNECT_NOTICE_GAP: Duration = Duration::from_secs(1);

#[derive(Debug)]
enum ChannelWriteOperation {
    /// The permit rides along so it is released once the write has actually
    /// reached russh, not when it was queued.
    Data(Vec<u8>, OutputPermit),
    ExtendedData(u32, Vec<u8>, OutputPermit),
    Eof,
    Close,
    ExitStatus(u32),
    ExitSignal(russh::Sig, bool, String, String),
    Flush(oneshot::Sender<()>),
}

/// The write side of one channel to the client
struct Lane {
    queue: mpsc::UnboundedSender<ChannelWriteOperation>,
    writer: AbortOnDropHandle<()>,
    /// Nothing is written after a close
    closed: bool,
}

/// The session's side of the client connection.
///
/// Each channel has a queue and a writer task of its own, so per-channel
/// ordering (data before EOF before close) holds without callers flushing by
/// hand, and a client that does not read one channel holds up no other.
///
/// The writer sends through the channel's write half, which waits for that
/// channel's window. russh is never left holding data it cannot send, which
/// would make it stop taking data for every channel.
///
/// Queueing never waits: the session event loop must not block on a write.
/// It completes russh handler callbacks, and the russh reader, blocked for as
/// long as a callback is outstanding, is the only thing that can process the
/// client's `CHANNEL_WINDOW_ADJUST` (#2494). What bounds the queues is the
/// per-channel output budget that target output carries.
///
/// A write is dropped while there is no channel to send it to: before the
/// client was told the channel is open, after it was closed, and after
/// [`ClientLink::close`]
pub struct ClientLink {
    lanes: HashMap<ChannelId, Lane>,
    handle: Option<Handle>,
    /// The russh task, which owns the client socket. Dropping the handle
    /// closes the connection. Without it the connection would last until
    /// russh's inactivity timer. `None` once closed
    protocol_task: Option<AbortOnDropHandle<Result<()>>>,
}

impl ClientLink {
    pub fn new(protocol_task: AbortOnDropHandle<Result<()>>) -> Self {
        Self {
            lanes: HashMap::new(),
            handle: None,
            protocol_task: Some(protocol_task),
        }
    }

    pub fn authenticated(&mut self, handle: Handle) {
        self.handle = Some(handle);
    }

    /// For opening channels toward the client. Writes go through the queues
    pub fn handle(&self) -> Option<Handle> {
        self.handle.clone()
    }

    /// Takes on a channel the client has been told is open
    pub fn add_channel(&mut self, channel: ChannelWriteHalf<Msg>) {
        let Some(handle) = self.handle.clone() else {
            return;
        };
        // Those of channels that are over
        self.lanes.retain(|_, lane| !lane.writer.is_finished());
        let id = channel.id();
        let (queue, operations) = mpsc::unbounded_channel();
        let writer =
            AbortOnDropHandle::new(tokio::spawn(write_channel(channel, handle, operations)));
        self.lanes.insert(
            id,
            Lane {
                queue,
                writer,
                closed: false,
            },
        );
    }

    /// The client closed the channel. What still waits for its window never
    /// gets one now
    pub fn channel_closed(&mut self, channel: ChannelId) {
        self.lanes.remove(&channel);
    }

    fn enqueue(&self, channel: ChannelId, operation: ChannelWriteOperation) -> Result<()> {
        match self.lanes.get(&channel) {
            Some(lane) if !lane.closed => lane
                .queue
                .send(operation)
                .map_err(|_| anyhow!("Client write queue has stopped")),
            _ => Ok(()),
        }
    }

    /// `permit` is the share of the channel's budget that target output holds.
    /// Warpgate's own output (service messages, the target menu) passes `None`:
    /// it is emitted per user interaction, not per target byte, so it needs no
    /// budget and must never wait for one.
    pub fn write<D: Into<Vec<u8>>>(
        &self,
        channel: ChannelId,
        data: D,
        permit: OutputPermit,
    ) -> Result<()> {
        self.enqueue(channel, ChannelWriteOperation::Data(data.into(), permit))
    }

    pub fn write_extended<D: Into<Vec<u8>>>(
        &self,
        channel: ChannelId,
        ext: u32,
        data: D,
        permit: OutputPermit,
    ) -> Result<()> {
        self.enqueue(
            channel,
            ChannelWriteOperation::ExtendedData(ext, data.into(), permit),
        )
    }

    pub fn eof(&self, channel: ChannelId) -> Result<()> {
        self.enqueue(channel, ChannelWriteOperation::Eof)
    }

    pub fn close_channel(&mut self, channel: ChannelId) -> Result<()> {
        self.enqueue(channel, ChannelWriteOperation::Close)?;
        if let Some(lane) = self.lanes.get_mut(&channel) {
            lane.closed = true;
        }
        Ok(())
    }

    pub fn exit_status(&self, channel: ChannelId, status: u32) -> Result<()> {
        self.enqueue(channel, ChannelWriteOperation::ExitStatus(status))
    }

    pub fn exit_signal(
        &self,
        channel: ChannelId,
        signal: russh::Sig,
        core_dumped: bool,
        message: String,
        lang_tag: String,
    ) -> Result<()> {
        self.enqueue(
            channel,
            ChannelWriteOperation::ExitSignal(signal, core_dumped, message, lang_tag),
        )
    }

    /// Waits until what was queued is sent, for at most
    /// [`DISCONNECT_FLUSH_TIMEOUT`]. `false` if the client took none of it: a
    /// client that reads any channel is still reading
    async fn flush(&self) -> bool {
        let pending = self
            .lanes
            .values()
            .filter_map(|lane| {
                let (reply, done) = oneshot::channel();
                lane.queue
                    .send(ChannelWriteOperation::Flush(reply))
                    .ok()
                    .map(|()| done)
            })
            .collect::<Vec<_>>();
        let deadline = Instant::now() + DISCONNECT_FLUSH_TIMEOUT;
        let total = pending.len();
        let mut stuck = 0;
        for done in pending {
            // An error means the writer ended, which it does after writing all
            // that was queued ahead
            if tokio::time::timeout_at(deadline, done).await.is_err() {
                stuck += 1;
            }
        }
        total == 0 || stuck < total
    }

    /// Close `channels` and then the connection, once the queued output was
    /// sent or timed out. Only the first call does anything
    pub async fn close(&mut self, channels: impl IntoIterator<Item = ChannelId>) {
        let Some(protocol_task) = self.protocol_task.take() else {
            return;
        };
        for channel in channels {
            let _ = self.close_channel(channel);
        }

        // Bounded: a client whose window is full never lets a queue drain, and
        // this runs on the event loop.
        let reading = self.flush().await;
        // What still waits for a window gets none now
        self.lanes.clear();

        // A flush only proves the messages reached russh's queue, so a
        // client that is reading gets a moment to receive them; one that
        // is not gets nothing more and is cut immediately. Spawned rather
        // than awaited: this can run inside a russh callback, and russh
        // cannot write anything until that callback returns.
        let delay = if reading {
            DISCONNECT_FLUSH_TIMEOUT
        } else {
            warn!("Client is not reading; closing its connection");
            Duration::ZERO
        };
        // A channel close says nothing about the connection, so a dead
        // target never gives the client a reason to let go of the socket
        // (#2520). It goes only to a client that is still reading, and
        // only after `DISCONNECT_NOTICE_GAP`.
        let handle = self.handle.take().filter(|_| reading);
        tokio::spawn(async move {
            if let Some(handle) = handle {
                tokio::time::sleep(DISCONNECT_NOTICE_GAP).await;
                let _ = tokio::time::timeout(
                    DISCONNECT_FLUSH_TIMEOUT,
                    handle.disconnect(
                        russh::Disconnect::ByApplication,
                        String::new(),
                        String::new(),
                    ),
                )
                .await;
            }
            tokio::time::sleep(delay.saturating_sub(DISCONNECT_NOTICE_GAP)).await;
            drop(protocol_task);
        });
    }
}

/// Writes one channel's queue, up to and including its close
async fn write_channel(
    channel: ChannelWriteHalf<Msg>,
    handle: Handle,
    mut operations: mpsc::UnboundedReceiver<ChannelWriteOperation>,
) {
    while let Some(operation) = operations.recv().await {
        match operation {
            ChannelWriteOperation::Data(data, _permit) => {
                let _ = channel.data_bytes(data).await;
            }
            ChannelWriteOperation::ExtendedData(ext, data, _permit) => {
                let _ = channel.extended_data_bytes(ext, data).await;
            }
            ChannelWriteOperation::Eof => {
                let _ = channel.eof().await;
            }
            ChannelWriteOperation::Close => {
                let _ = channel.close().await;
                break;
            }
            ChannelWriteOperation::ExitStatus(status) => {
                let _ = channel.exit_status(status).await;
            }
            ChannelWriteOperation::ExitSignal(signal, core_dumped, message, lang_tag) => {
                let _ = handle
                    .exit_signal_request(channel.id(), signal, core_dumped, message, lang_tag)
                    .await;
            }
            ChannelWriteOperation::Flush(reply) => {
                let _ = reply.send(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use russh::keys::ssh_encoding::{Decode, Decoder};
    use tokio::io::AsyncReadExt;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn close_ends_the_connection_and_later_writes_are_dropped() {
        let (mut peer, stream) = tokio::io::duplex(64);
        let protocol_task = AbortOnDropHandle::new(tokio::spawn(async move {
            let _stream = stream;
            std::future::pending::<Result<()>>().await
        }));
        let mut link = ClientLink::new(protocol_task);

        link.close([]).await;
        assert_eq!(peer.read(&mut [0u8; 1]).await.unwrap(), 0);

        link.close([]).await;
        let channel = ChannelId::decode(&mut Decoder::new(&[0, 0, 0, 1][..]).unwrap()).unwrap();
        assert!(link.eof(channel).is_ok());
    }
}
