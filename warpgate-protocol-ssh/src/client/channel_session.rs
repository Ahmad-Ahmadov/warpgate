use anyhow::Result;
use bytes::Bytes;
use russh::Channel;
use russh::client::Msg;
use tokio::sync::mpsc::{Sender, UnboundedReceiver};
use tracing::*;
use uuid::Uuid;
use warpgate_common::UserSessionId;

use super::error::SshClientError;
use super::sftp_gate::{FileChannel, Relay, SftpViolation};
use crate::{ChannelOperation, PtyRequest, RCEvent};

pub struct SessionChannel {
    client_channel: Channel<Msg>,
    channel_id: Uuid,
    ops_rx: UnboundedReceiver<ChannelOperation>,
    events_tx: Sender<RCEvent>,
    session_id: UserSessionId,
    closed: bool,
    /// Set when the control policies limit file transfer: everything passes through it.
    files: Option<FileChannel>,
}

impl SessionChannel {
    pub const fn new(
        client_channel: Channel<Msg>,
        channel_id: Uuid,
        ops_rx: UnboundedReceiver<ChannelOperation>,
        events_tx: Sender<RCEvent>,
        session_id: UserSessionId,
        files: Option<FileChannel>,
    ) -> Self {
        Self {
            client_channel,
            channel_id,
            ops_rx,
            events_tx,
            session_id,
            closed: false,
            files,
        }
    }

    pub async fn run(mut self) -> Result<(), SshClientError> {
        loop {
            tokio::select! {
                incoming_data = self.ops_rx.recv() => {
                    match incoming_data {
                        Some(ChannelOperation::Data(data)) => {
                            if let Some(files) = &mut self.files {
                                let relayed = files.client_sent(&data);
                                if !self.relay(relayed).await? {
                                    break;
                                }
                            } else {
                                self.client_channel.data(&*data).await?;
                            }
                        }
                        Some(ChannelOperation::ExtendedData { ext, data }) => {
                            if self.files.as_ref().is_none_or(FileChannel::takes_extended_data) {
                                self.client_channel.extended_data(ext, &*data).await?;
                            }
                        }
                        Some(ChannelOperation::RequestPty(request)) => {
                            let request = match &mut self.files {
                                Some(files) => files.request_pty(request),
                                None => Some(request),
                            };
                            if let Some(request) = request {
                                self.request_pty(&request).await?;
                            }
                        }
                        Some(ChannelOperation::ResizePty(request)) => {
                            let request = match &mut self.files {
                                Some(files) => files.resize_pty(request),
                                None => Some(request),
                            };
                            if let Some(request) = request {
                                self.client_channel.window_change(
                                    request.col_width,
                                    request.row_height,
                                    request.pix_width,
                                    request.pix_height,
                                ).await?;
                            }
                        },
                        Some(ChannelOperation::RequestShell) => {
                            self.start_program(None).await?;
                            self.client_channel.request_shell(true).await?;
                        },
                        Some(ChannelOperation::RequestEnv(name, value)) => {
                            self.client_channel.set_env(false, name, value).await?;
                        },
                        Some(ChannelOperation::RequestExec(command)) => {
                            self.start_program(None).await?;
                            self.client_channel.exec(true, command).await?;
                        },
                        Some(ChannelOperation::RequestSubsystem(name)) => {
                            self.start_program(Some(&name)).await?;
                            self.client_channel.request_subsystem(true, &name).await?;
                        },
                        Some(ChannelOperation::Eof) => {
                            // Held back while requests before it are.
                            if self.files.as_mut().is_none_or(FileChannel::client_eof) {
                                self.client_channel.eof().await?;
                            }
                        },
                        Some(ChannelOperation::Signal(signal)) => {
                            self.client_channel.signal(signal).await?;
                        },
                        Some(ChannelOperation::OpenShell | ChannelOperation::OpenDirectTCPIP { .. } | ChannelOperation::OpenDirectStreamlocal { .. } | ChannelOperation::OpenX11 { .. }) => unreachable!(),
                        Some(ChannelOperation::RequestX11(request)) => {
                            self.client_channel.request_x11(
                                false,
                                request.single_conection,
                                request.x11_auth_protocol,
                                request.x11_auth_cookie,
                                request.x11_screen_number,
                            ).await?;
                        },
                        Some(ChannelOperation::AgentForward) => {
                            self.client_channel.agent_forward(false).await?;
                        }
                        Some(ChannelOperation::Close)
                        | None => break,
                    }
                }
                channel_event = self.client_channel.wait() => {
                    match channel_event {
                        Some(russh::ChannelMsg::Data { data }) => {
                            let bytes: &[u8] = &data;
                            debug!("channel data: {bytes:?}");
                            if let Some(files) = &mut self.files {
                                let relayed = files.target_sent(bytes);
                                if !self.relay(relayed).await? {
                                    break;
                                }
                                if self.files.as_mut().is_some_and(FileChannel::take_eof) {
                                    self.client_channel.eof().await?;
                                }
                            } else {
                                self.events_tx.send(RCEvent::Output(
                                    self.channel_id,
                                    Bytes::from(bytes.to_vec()),
                                )).await.map_err(|_| SshClientError::MpscError)?;
                            }
                        }
                        Some(russh::ChannelMsg::Close) => {
                            break;
                        },
                        // The client gets its replies from the russh handler, and
                        // only shell/exec/subsystem ask the target for one, so this
                        // is the target refusing to start the session.
                        Some(russh::ChannelMsg::Failure) => {
                            warn!(channel=%self.channel_id, "Target refused to start the session");
                            break;
                        },
                        Some(russh::ChannelMsg::Eof) => {
                            self.events_tx.send(RCEvent::Eof(self.channel_id)).await.map_err(|_| SshClientError::MpscError)?;
                        }
                        Some(russh::ChannelMsg::ExitStatus { exit_status }) => {
                            self.events_tx.send(RCEvent::ExitStatus(self.channel_id, exit_status)).await.map_err(|_| SshClientError::MpscError)?;
                        }
                        Some(russh::ChannelMsg::ExitSignal {
                            core_dumped, error_message, lang_tag, signal_name
                        }) => {
                            self.events_tx.send(RCEvent::ExitSignal {
                                channel: self.channel_id, core_dumped, error_message, lang_tag, signal_name
                            }).await.map_err(|_| SshClientError::MpscError)?;
                        },
                        Some(russh::ChannelMsg::Success | russh::ChannelMsg::WindowAdjusted { .. } | russh::ChannelMsg::XonXoff { .. }) => { }
                        Some(russh::ChannelMsg::ExtendedData { data, ext }) => {
                            let data: &[u8] = &data;
                            self.events_tx.send(RCEvent::ExtendedData {
                                channel: self.channel_id,
                                data: Bytes::from(data.to_vec()),
                                ext,
                            }).await.map_err(|_| SshClientError::MpscError)?;
                        }
                        Some(msg) => {
                            warn!("unhandled channel message: {:?}", msg);
                        }
                        None => {
                            break
                        },
                    }
                }
            }
        }
        self.close_and_wait().await;
        Ok(())
    }

    async fn request_pty(&mut self, request: &PtyRequest) -> Result<(), SshClientError> {
        self.client_channel
            .request_pty(
                false,
                &request.term,
                request.col_width,
                request.row_height,
                request.pix_width,
                request.pix_height,
                &request.modes,
            )
            .await?;
        Ok(())
    }

    /// Tells the file gate what is about to run, and asks for the terminal it was holding.
    async fn start_program(&mut self, subsystem: Option<&str>) -> Result<(), SshClientError> {
        let held = self.files.as_mut().and_then(|files| files.start(subsystem));
        if let Some(request) = held {
            self.request_pty(&request).await?;
        }
        Ok(())
    }

    /// Sends on what the file gate let through, each way. `false` when the stream cannot be
    /// followed, so the channel has to end.
    async fn relay(
        &mut self,
        relayed: Result<Relay, SftpViolation>,
    ) -> Result<bool, SshClientError> {
        let relay = match relayed {
            Ok(relay) => relay,
            Err(violation) => {
                warn!(channel=%self.channel_id, session=%self.session_id, %violation, "Command control ends a file transfer it cannot follow");
                return Ok(false);
            }
        };
        if !relay.to_target.is_empty() {
            self.client_channel.data(&*relay.to_target).await?;
        }
        if !relay.to_client.is_empty() {
            self.events_tx
                .send(RCEvent::Output(
                    self.channel_id,
                    Bytes::from(relay.to_client),
                ))
                .await
                .map_err(|_| SshClientError::MpscError)?;
        }
        Ok(true)
    }

    /// Delivers the close, rather than attempting it.
    ///
    /// `events_tx` holds 1024 events and every chunk of target output takes one
    /// of them, so a session that has just streamed a large amount leaves the
    /// queue full at exactly the moment the channel ends. `try_send` then fails,
    /// the close is discarded, and the client is never told its channel is over.
    async fn close_and_wait(&mut self) {
        if !self.closed {
            let _ = self.events_tx.send(RCEvent::Close(self.channel_id)).await;
            self.closed = true;
        }
    }

    /// The same, for `Drop`, where there is nothing to await with.
    fn close(&mut self) {
        if !self.closed {
            let _ = self.events_tx.try_send(RCEvent::Close(self.channel_id));
            self.closed = true;
        }
    }
}

impl Drop for SessionChannel {
    fn drop(&mut self) {
        let () = self.close();
        info!(channel=%self.channel_id, session=%self.session_id, "Closed");
    }
}
