use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use russh::client::{Handle, Msg};
use russh::{Channel, ChannelMsg, Sig};
use tokio::sync::mpsc::{Sender, UnboundedReceiver};
use tracing::*;
use uuid::Uuid;
use warpgate_common::{SshRequest, UserSessionId};
use warpgate_core::control_policy::ConnectionControls;

use super::console::{Action, Console};
use super::error::SshClientError;
use super::handler::ClientHandler;
use super::sftp_gate::{FileChannel, Relay, SftpViolation};
use crate::{ChannelOperation, PtyRequest, RCEvent};

/// The most environment variables kept to give the console's commands.
const MAX_CONSOLE_ENV: usize = 64;

/// What a restricted console needs to run commands with.
pub struct ConsoleHost {
    pub session: Arc<Handle<ClientHandler>>,
    pub controls: ConnectionControls,
}

pub struct SessionChannel {
    client_channel: Channel<Msg>,
    channel_id: Uuid,
    ops_rx: UnboundedReceiver<ChannelOperation>,
    events_tx: Sender<RCEvent>,
    session_id: UserSessionId,
    closed: bool,
    /// Set when the control policies limit file transfer: everything passes through it.
    files: Option<FileChannel>,
    /// Set when the control policies offer a restricted console instead of a shell.
    console: Option<ConsoleHost>,
    /// The client asked for a terminal.
    terminal: bool,
    /// Environment variables the client set, for the console's commands.
    env: Vec<(String, String)>,
}

impl SessionChannel {
    pub const fn new(
        client_channel: Channel<Msg>,
        channel_id: Uuid,
        ops_rx: UnboundedReceiver<ChannelOperation>,
        events_tx: Sender<RCEvent>,
        session_id: UserSessionId,
        files: Option<FileChannel>,
        console: Option<ConsoleHost>,
    ) -> Self {
        Self {
            client_channel,
            channel_id,
            ops_rx,
            events_tx,
            session_id,
            closed: false,
            files,
            console,
            terminal: false,
            env: Vec::new(),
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
                            self.terminal = true;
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
                            if self.console.is_some() && self.env.len() < MAX_CONSOLE_ENV {
                                self.env.push((name.clone(), value.clone()));
                            }
                            self.client_channel.set_env(false, name, value).await?;
                        },
                        Some(ChannelOperation::RequestConsole) => {
                            if let Some(host) = self.console.take() {
                                self.run_console(host).await?;
                            }
                            break;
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

    /// Stands in for the shell the policies refuse: reads lines, and runs each one they
    /// allow on a channel of its own. Returns when the console is over.
    async fn run_console(&mut self, host: ConsoleHost) -> Result<(), SshClientError> {
        let mut console = Console::new(&host.controls.connected_to(), self.terminal);
        let mut running: Option<Channel<Msg>> = None;
        // Of the command that is running.
        let mut status = 255;
        let mut last_byte = 0;
        let mut actions = VecDeque::from(console.start());
        loop {
            while let Some(action) = actions.pop_front() {
                match action {
                    Action::Show(bytes) => {
                        self.send_event(RCEvent::Output(self.channel_id, bytes.into()))
                            .await?;
                    }
                    Action::Say(message) => self.say(&message).await?,
                    Action::Run(line) => match self.run_line(&host, line).await {
                        Ok(channel) => {
                            running = Some(channel);
                            status = 255;
                        }
                        Err((why, code)) => {
                            self.say(&why).await?;
                            actions.extend(console.finished(code));
                        }
                    },
                    Action::Interrupt => {
                        if let Some(channel) = running.take() {
                            stop(channel).await;
                            if self.terminal {
                                self.say("^C").await?;
                            }
                            actions.extend(console.finished(130));
                        }
                    }
                    Action::Exit(code) => {
                        if let Some(channel) = running.take() {
                            stop(channel).await;
                        }
                        self.send_event(RCEvent::ExitStatus(self.channel_id, code))
                            .await?;
                        self.send_event(RCEvent::Eof(self.channel_id)).await?;
                        let _ = self.client_channel.close().await;
                        return Ok(());
                    }
                }
            }
            tokio::select! {
                operation = self.ops_rx.recv() => match operation {
                    Some(ChannelOperation::Data(data)) => actions.extend(console.input(&data)),
                    Some(ChannelOperation::Eof) => actions.extend(console.eof()),
                    Some(ChannelOperation::Signal(Sig::INT)) => actions.push_back(Action::Interrupt),
                    Some(ChannelOperation::Close) | None => break,
                    // Nothing else starts or changes anything here.
                    Some(_) => {}
                },
                message = next_message(&mut running) => match message {
                    Some(ChannelMsg::Data { data }) => {
                        self.command_output(&data, None, &mut last_byte).await?;
                    }
                    Some(ChannelMsg::ExtendedData { data, ext }) => {
                        self.command_output(&data, Some(ext), &mut last_byte).await?;
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => status = exit_status,
                    Some(ChannelMsg::Failure) => {
                        running = None;
                        self.say("the target refused to run the command").await?;
                        actions.extend(console.finished(126));
                    }
                    Some(ChannelMsg::Close) | None => {
                        running = None;
                        actions.extend(console.finished(status));
                    }
                    Some(_) => {}
                },
                // The session channel on the target going away ends the console.
                message = self.client_channel.wait() => {
                    if matches!(message, Some(ChannelMsg::Close) | None) {
                        break;
                    }
                }
            }
        }
        if let Some(channel) = running.take() {
            stop(channel).await;
        }
        Ok(())
    }

    /// Checks a console line as a command and starts it. `Err` is what to say, and the exit
    /// status. The line is never logged.
    async fn run_line(
        &mut self,
        host: &ConsoleHost,
        line: String,
    ) -> Result<Channel<Msg>, (String, u32)> {
        let decided = host.controls.admit(
            self.session_id.0,
            Some(self.channel_id),
            &SshRequest::Exec(&line),
        );
        let command = match decided {
            Ok(rewritten) => rewritten.unwrap_or(line),
            Err(refusal) => return Err((refusal.to_string(), 126)),
        };
        match start_command(&host.session, self.env.clone(), command).await {
            Ok(channel) => Ok(channel),
            Err(error) => {
                warn!(channel=%self.channel_id, %error, "Could not run a console command");
                Err(("the target did not run the command".into(), 255))
            }
        }
    }

    /// Passes on what a console command wrote. A terminal gets its line ends as one would
    /// have sent them.
    async fn command_output(
        &mut self,
        data: &[u8],
        ext: Option<u32>,
        last_byte: &mut u8,
    ) -> Result<(), SshClientError> {
        let channel = self.channel_id;
        let event = if self.terminal {
            let mut converted = Vec::with_capacity(data.len());
            for &byte in data {
                if byte == b'\n' && *last_byte != b'\r' {
                    converted.push(b'\r');
                }
                converted.push(byte);
                *last_byte = byte;
            }
            RCEvent::Output(channel, converted.into())
        } else {
            let data = Bytes::copy_from_slice(data);
            match ext {
                Some(ext) => RCEvent::ExtendedData { channel, data, ext },
                None => RCEvent::Output(channel, data),
            }
        };
        self.send_event(event).await
    }

    /// A message of the console's own: on the terminal, or else on standard error.
    async fn say(&mut self, message: &str) -> Result<(), SshClientError> {
        let channel = self.channel_id;
        let event = if self.terminal {
            RCEvent::Output(channel, format!("{message}\r\n").into())
        } else {
            RCEvent::ExtendedData {
                channel,
                data: format!("{message}\n").into(),
                ext: 1,
            }
        };
        self.send_event(event).await
    }

    async fn send_event(&mut self, event: RCEvent) -> Result<(), SshClientError> {
        self.events_tx
            .send(event)
            .await
            .map_err(|_| SshClientError::MpscError)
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

/// Runs `command` on a channel of its own, with no input.
async fn start_command(
    session: &Handle<ClientHandler>,
    env: Vec<(String, String)>,
    command: String,
) -> Result<Channel<Msg>, russh::Error> {
    let channel = session.channel_open_session().await?;
    for (name, value) in env {
        channel.set_env(false, name, value).await?;
    }
    channel.exec(true, command).await?;
    channel.eof().await?;
    Ok(channel)
}

/// Stops a console command. Its channel is dropped, so what it goes on writing is not waited
/// for and cannot hold up the connection.
async fn stop(channel: Channel<Msg>) {
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        let _ = channel.signal(Sig::INT).await;
        let _ = channel.close().await;
    })
    .await;
}

/// The next message of the running command; never, when none is running.
async fn next_message(running: &mut Option<Channel<Msg>>) -> Option<ChannelMsg> {
    match running {
        Some(channel) => channel.wait().await,
        None => std::future::pending().await,
    }
}

impl Drop for SessionChannel {
    fn drop(&mut self) {
        let () = self.close();
        info!(channel=%self.channel_id, session=%self.session_id, "Closed");
    }
}
