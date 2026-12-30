use anyhow::Result;
use bytes::Bytes;
use russh::client::Msg;
use russh::{Channel, ChannelReadHalf};
use tokio::sync::mpsc::{Sender, UnboundedReceiver};
use tracing::*;
use uuid::Uuid;
use warpgate_common::UserSessionId;

use super::error::SshClientError;
use super::output_budget::{Ending, OutputBudget};
use super::target_writer::TargetWriter;
use crate::{ChannelOperation, RCEvent};

pub struct DirectTCPIPChannel {
    reader: ChannelReadHalf,
    writer: TargetWriter,
    channel_id: Uuid,
    ops_rx: UnboundedReceiver<ChannelOperation>,
    events_tx: Sender<RCEvent>,
    session_id: UserSessionId,
    output_budget: OutputBudget,
    ending: Ending,
}

impl DirectTCPIPChannel {
    pub fn new(
        client_channel: Channel<Msg>,
        channel_id: Uuid,
        ops_rx: UnboundedReceiver<ChannelOperation>,
        events_tx: Sender<RCEvent>,
        session_id: UserSessionId,
    ) -> Self {
        let (reader, writer) = client_channel.split();
        Self {
            reader,
            writer: TargetWriter::new(writer),
            channel_id,
            ops_rx,
            events_tx,
            session_id,
            output_budget: OutputBudget::for_channel(),
            ending: Ending::default(),
        }
    }

    /// Exactly one `RCEvent::Close` is delivered for the channel however the pump ends —
    /// the target closing it, Warpgate closing it, or an error — so the client side of a
    /// forwarded connection is never left open.
    pub async fn run(mut self) -> Result<(), SshClientError> {
        let result = self.pump().await;
        let _ = self.events_tx.send(RCEvent::Close(self.channel_id)).await;
        self.writer.close(&mut self.reader).await;
        result
    }

    async fn pump(&mut self) -> Result<(), SshClientError> {
        loop {
            tokio::select! {
                incoming_data = self.ops_rx.recv() => {
                    match incoming_data {
                        Some(operation @ (ChannelOperation::Data(_) | ChannelOperation::Eof)) => {
                            self.writer.send(operation);
                        }
                        Some(ChannelOperation::Close)|None => break,
                        Some(operation) => {
                            warn!(client_channel=%self.channel_id, ?operation, session=%self.session_id, "unexpected client_channel operation");
                        }
                    }
                }
                channel_event = self.reader.wait() => {
                    match channel_event {
                        Some(russh::ChannelMsg::Data { data }) => {
                            let bytes: &[u8] = &data;
                            let permit = self.output_budget.claim(bytes.len()).await;
                            self.events_tx.send(RCEvent::Output(
                                self.channel_id,
                                Bytes::from(bytes.to_vec()),
                                permit,
                            )).await.map_err(|_| SshClientError::MpscError)?;
                        }
                        Some(russh::ChannelMsg::Close) | None => break,
                        Some(russh::ChannelMsg::Eof) => {
                            if self.ending.eof() {
                                self.events_tx.send(RCEvent::Eof(self.channel_id)).await.map_err(|_| SshClientError::MpscError)?;
                            }
                        }
                        // The target made room for more of what is written to it
                        Some(russh::ChannelMsg::WindowAdjusted { .. }) => {}
                        Some(operation) => {
                            warn!(client_channel=%self.channel_id, ?operation, session=%self.session_id, "unexpected client_channel operation");
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

impl Drop for DirectTCPIPChannel {
    fn drop(&mut self) {
        info!(client_channel=%self.channel_id, session=%self.session_id, "Closed");
    }
}
