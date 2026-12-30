use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use russh::client::{Handle, Msg};
use russh::{Channel, ChannelMsg, ChannelReadHalf, Sig};
use tokio::sync::mpsc::{Sender, UnboundedReceiver};
use tracing::*;
use uuid::Uuid;
use warpgate_common::{SshRequest, UserSessionId};
use warpgate_core::control_policy::ConnectionControls;

use super::console::{Action, Console};
use super::console_cd::{Move, Place, command_in, parse_cd, resolved_directory, resolving_command};
use super::error::SshClientError;
use super::handler::ClientHandler;
use super::output_budget::{Ending, OutputBudget, clip_exit_text};
use super::sftp_gate::{FileChannel, Relay, SftpViolation};
use super::target_writer::TargetWriter;
use crate::{ChannelOperation, RCEvent};

/// The most environment variables kept to give the console's commands.
const MAX_CONSOLE_ENV: usize = 64;
/// The most kept of what a `cd` prints: its last line says where it got to.
const MAX_MOVE_OUTPUT: usize = 8 * 1024;

/// What a restricted console needs to run commands with.
pub struct ConsoleHost {
    pub session: Arc<Handle<ClientHandler>>,
    pub controls: ConnectionControls,
}

/// What the restricted console has running on the target.
struct Job {
    channel: Channel<Msg>,
    /// For a `cd`: what it has printed, which is where it got to.
    moving: Option<Vec<u8>>,
}

/// How a console line was taken up.
enum Started {
    Job(Job),
    /// A `cd` that needed nothing from the target.
    Moved,
}

pub struct SessionChannel {
    reader: ChannelReadHalf,
    writer: TargetWriter,
    output_budget: OutputBudget,
    ending: Ending,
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
    /// How wide that terminal is, for the console's line editing.
    columns: u16,
    /// Environment variables the client set, for the console's commands.
    env: Vec<(String, String)>,
}

impl SessionChannel {
    pub fn new(
        client_channel: Channel<Msg>,
        channel_id: Uuid,
        ops_rx: UnboundedReceiver<ChannelOperation>,
        events_tx: Sender<RCEvent>,
        session_id: UserSessionId,
        files: Option<FileChannel>,
        console: Option<ConsoleHost>,
    ) -> Self {
        let (reader, writer) = client_channel.split();
        Self {
            reader,
            writer: TargetWriter::new(writer),
            output_budget: OutputBudget::for_channel(),
            ending: Ending::default(),
            channel_id,
            ops_rx,
            events_tx,
            session_id,
            closed: false,
            files,
            console,
            terminal: false,
            columns: 80,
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
                                self.writer.send(ChannelOperation::Data(data));
                            }
                        }
                        Some(operation @ ChannelOperation::ExtendedData { .. }) => {
                            if self.files.as_ref().is_none_or(FileChannel::takes_extended_data) {
                                self.writer.send(operation);
                            }
                        }
                        Some(ChannelOperation::RequestPty(request)) => {
                            self.terminal = true;
                            self.columns = request.screen_size().0;
                            let request = match &mut self.files {
                                Some(files) => files.request_pty(request),
                                None => Some(request),
                            };
                            if let Some(request) = request {
                                self.writer.send(ChannelOperation::RequestPty(request));
                            }
                        }
                        Some(ChannelOperation::ResizePty(request)) => {
                            self.columns = request.screen_size().0;
                            let request = match &mut self.files {
                                Some(files) => files.resize_pty(request),
                                None => Some(request),
                            };
                            if let Some(request) = request {
                                self.writer.send(ChannelOperation::ResizePty(request));
                            }
                        },
                        Some(ChannelOperation::RequestShell) => {
                            self.start_program(None);
                            self.writer.send(ChannelOperation::RequestShell);
                        },
                        Some(ChannelOperation::RequestEnv(name, value)) => {
                            if self.console.is_some() && self.env.len() < MAX_CONSOLE_ENV {
                                self.env.push((name.clone(), value.clone()));
                            }
                            self.writer.send(ChannelOperation::RequestEnv(name, value));
                        },
                        Some(ChannelOperation::RequestConsole) => {
                            if let Some(host) = self.console.take() {
                                self.run_console(host).await?;
                            }
                            break;
                        },
                        Some(ChannelOperation::RequestExec(command)) => {
                            self.start_program(None);
                            self.writer.send(ChannelOperation::RequestExec(command));
                        },
                        Some(ChannelOperation::RequestSubsystem(name)) => {
                            self.start_program(Some(&name));
                            self.writer.send(ChannelOperation::RequestSubsystem(name));
                        },
                        Some(ChannelOperation::Eof) => {
                            // Held back while requests before it are.
                            if self.files.as_mut().is_none_or(FileChannel::client_eof) {
                                self.writer.send(ChannelOperation::Eof);
                            }
                        },
                        Some(ChannelOperation::OpenShell | ChannelOperation::OpenDirectTCPIP { .. } | ChannelOperation::OpenDirectStreamlocal { .. } | ChannelOperation::OpenX11 { .. }) => unreachable!(),
                        Some(
                            operation @ (ChannelOperation::Signal(_)
                            | ChannelOperation::RequestX11(_)
                            | ChannelOperation::AgentForward),
                        ) => self.writer.send(operation),
                        Some(ChannelOperation::Close)
                        | None => break,
                    }
                }
                channel_event = self.reader.wait() => {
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
                                    self.writer.send(ChannelOperation::Eof);
                                }
                            } else {
                                self.output(Bytes::from(bytes.to_vec())).await?;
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
                            if self.ending.eof() {
                                self.send_event(RCEvent::Eof(self.channel_id)).await?;
                            }
                        }
                        Some(russh::ChannelMsg::ExitStatus { exit_status }) => {
                            if self.ending.exit_status() {
                                self.send_event(RCEvent::ExitStatus(self.channel_id, exit_status)).await?;
                            }
                        }
                        Some(russh::ChannelMsg::ExitSignal {
                            core_dumped, error_message, lang_tag, signal_name
                        }) => {
                            if self.ending.exit_signal() {
                                self.send_event(RCEvent::ExitSignal {
                                    channel: self.channel_id,
                                    core_dumped,
                                    error_message: clip_exit_text(error_message),
                                    lang_tag: clip_exit_text(lang_tag),
                                    signal_name,
                                }).await?;
                            }
                        },
                        Some(russh::ChannelMsg::Success | russh::ChannelMsg::WindowAdjusted { .. } | russh::ChannelMsg::XonXoff { .. }) => { }
                        Some(russh::ChannelMsg::ExtendedData { data, ext }) => {
                            self.error_output(Bytes::from(data.to_vec()), ext).await?;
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
        self.writer.close(&mut self.reader).await;
        Ok(())
    }

    /// Stands in for the shell the policies refuse: reads lines, and runs each one they
    /// allow on a channel of its own. Returns when the console is over.
    async fn run_console(&mut self, host: ConsoleHost) -> Result<(), SshClientError> {
        let mut console = Console::new(&host.controls.connected_to(), self.terminal)
            .with_guide(&host.controls.console_guide());
        console.resize(self.columns);
        let mut place = Place::default();
        let mut running: Option<Job> = None;
        // Of the command that is running.
        let mut status = 255;
        let mut last_byte = b'\n';
        let mut actions = VecDeque::from(console.start());
        loop {
            while let Some(action) = actions.pop_front() {
                match action {
                    Action::Show(bytes) => self.output(bytes.into()).await?,
                    Action::Say(message) => self.say(&message).await?,
                    Action::Help(lines) => {
                        for line in lines {
                            self.say(&line).await?;
                        }
                        actions.extend(console.finished(0));
                    }
                    Action::Run(line) => match self.run_line(&host, &mut place, line).await {
                        Ok(Started::Job(job)) => {
                            running = Some(job);
                            status = 255;
                            last_byte = b'\n';
                        }
                        Ok(Started::Moved) => {
                            console.set_directory(place.current());
                            actions.extend(console.finished(0));
                        }
                        Err((why, code)) => {
                            self.say(&why).await?;
                            actions.extend(console.finished(code));
                        }
                    },
                    Action::Interrupt => {
                        if let Some(job) = running.take() {
                            stop(job.channel).await;
                            if self.terminal {
                                self.say("^C").await?;
                            }
                            actions.extend(console.finished(130));
                        }
                    }
                    Action::Exit(code) => {
                        if let Some(job) = running.take() {
                            stop(job.channel).await;
                        }
                        self.send_event(RCEvent::ExitStatus(self.channel_id, code))
                            .await?;
                        self.send_event(RCEvent::Eof(self.channel_id)).await?;
                        self.writer.send(ChannelOperation::Close);
                        return Ok(());
                    }
                }
            }
            // Input is taken a step at a time, each once what the last one gave has been
            // sent: a few keys can draw many bytes.
            if console.has_more() {
                actions.extend(console.resume());
                continue;
            }
            tokio::select! {
                operation = self.ops_rx.recv() => match operation {
                    Some(ChannelOperation::Data(data)) => actions.extend(console.input(&data)),
                    Some(ChannelOperation::Eof) => actions.extend(console.eof()),
                    Some(ChannelOperation::Signal(Sig::INT)) => actions.push_back(Action::Interrupt),
                    Some(ChannelOperation::ResizePty(request)) => {
                        console.resize(request.screen_size().0);
                    }
                    Some(ChannelOperation::Close) | None => break,
                    // Nothing else starts or changes anything here.
                    Some(_) => {}
                },
                message = next_message(&mut running) => match message {
                    Some(ChannelMsg::Data { data }) => {
                        match running.as_mut().and_then(|job| job.moving.as_mut()) {
                            Some(printed) => {
                                printed.extend_from_slice(&data);
                                let excess = printed.len().saturating_sub(MAX_MOVE_OUTPUT);
                                printed.drain(..excess);
                            }
                            None => self.command_output(&data, None, &mut last_byte).await?,
                        }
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
                        let printed = running.take().and_then(|job| job.moving);
                        self.end_line(&mut last_byte).await?;
                        if let Some(printed) = printed
                            && status == 0
                        {
                            status = self.arrive(&host, &mut place, &printed).await?;
                            console.set_directory(place.current());
                        }
                        actions.extend(console.finished(status));
                    }
                    Some(_) => {}
                },
                // The session channel on the target going away ends the console.
                message = self.reader.wait() => {
                    if matches!(message, Some(ChannelMsg::Close) | None) {
                        break;
                    }
                }
            }
        }
        if let Some(job) = running.take() {
            stop(job.channel).await;
        }
        Ok(())
    }

    /// Takes up a console line: a `cd`, or else a command to check and start. `Err` is what
    /// to say, and the exit status. The line is never logged.
    async fn run_line(
        &mut self,
        host: &ConsoleHost,
        place: &mut Place,
        line: String,
    ) -> Result<Started, (String, u32)> {
        match parse_cd(&line) {
            Some(Ok(to)) => return self.change_directory(host, place, to).await,
            Some(Err(why)) => return Err((why.into(), 1)),
            None => {}
        }
        let decided = host.controls.admit(
            self.session_id.0,
            Some(self.channel_id),
            &SshRequest::Exec(&line),
        );
        let command = match decided {
            Ok(rewritten) => rewritten.unwrap_or(line),
            Err(refusal) => {
                let why = format!("{refusal} Type `help` to see what is allowed.");
                return Err((why, 126));
            }
        };
        // The command is checked as typed; where it runs is Warpgate's to add.
        let command = match place.current() {
            Some(directory) => command_in(directory, &command),
            None => command,
        };
        self.start_job(host, command, None).await
    }

    /// `cd`: asks the target where the path leads. [`Self::arrive`] takes it from there.
    async fn change_directory(
        &mut self,
        host: &ConsoleHost,
        place: &mut Place,
        to: Move,
    ) -> Result<Started, (String, u32)> {
        let to = match to {
            Move::Back => place
                .back()
                .ok_or_else(|| ("cd: there is nowhere to go back to".to_owned(), 1_u32))?,
            to => to,
        };
        let Move::To(to) = to else {
            // Home is where every command starts anyway.
            place.go(None);
            return Ok(Started::Moved);
        };
        // Not even looked up when no policy lets `cd` move.
        host.controls
            .admit_directory(self.session_id.0, self.channel_id, None)
            .map_err(|refusal| (refusal.to_string(), 126_u32))?;
        let command = resolving_command(place.current(), &to);
        self.start_job(host, command, Some(Vec::new())).await
    }

    /// Goes where a `cd` got to, if the policies allow being there. Returns its exit status.
    async fn arrive(
        &mut self,
        host: &ConsoleHost,
        place: &mut Place,
        printed: &[u8],
    ) -> Result<u32, SshClientError> {
        let Some(directory) = resolved_directory(printed) else {
            self.say("cd: the target did not say where that leads")
                .await?;
            return Ok(1);
        };
        let admitted =
            host.controls
                .admit_directory(self.session_id.0, self.channel_id, Some(&directory));
        match admitted {
            Ok(()) => {
                place.go(Some(directory));
                Ok(0)
            }
            Err(refusal) => {
                self.say(&refusal.to_string()).await?;
                Ok(126)
            }
        }
    }

    async fn start_job(
        &mut self,
        host: &ConsoleHost,
        command: String,
        moving: Option<Vec<u8>>,
    ) -> Result<Started, (String, u32)> {
        match start_command(&host.session, self.env.clone(), command).await {
            Ok(channel) => Ok(Started::Job(Job { channel, moving })),
            Err(error) => {
                warn!(channel=%self.channel_id, %error, "Could not run a console command");
                Err(("the target did not run the command".into(), 255))
            }
        }
    }

    /// Starts a new line on the terminal if what a command wrote did not end one, so the
    /// prompt starts at the left.
    async fn end_line(&mut self, last_byte: &mut u8) -> Result<(), SshClientError> {
        if self.terminal && *last_byte != b'\n' {
            *last_byte = b'\n';
            self.output(Bytes::from_static(b"\r\n")).await?;
        }
        Ok(())
    }

    /// Passes on what a console command wrote. A terminal gets its line ends as one would
    /// have sent them.
    async fn command_output(
        &mut self,
        data: &[u8],
        ext: Option<u32>,
        last_byte: &mut u8,
    ) -> Result<(), SshClientError> {
        if self.terminal {
            let mut converted = Vec::with_capacity(data.len());
            for &byte in data {
                if byte == b'\n' && *last_byte != b'\r' {
                    converted.push(b'\r');
                }
                converted.push(byte);
                *last_byte = byte;
            }
            return self.output(converted.into()).await;
        }
        let data = Bytes::copy_from_slice(data);
        match ext {
            Some(ext) => self.error_output(data, ext).await,
            None => self.output(data).await,
        }
    }

    /// A message of the console's own: on the terminal, or else on standard error.
    async fn say(&mut self, message: &str) -> Result<(), SshClientError> {
        if self.terminal {
            self.output(format!("{message}\r\n").into()).await
        } else {
            self.error_output(format!("{message}\n").into(), 1).await
        }
    }

    /// Waits while the client is behind on this channel
    async fn output(&mut self, data: Bytes) -> Result<(), SshClientError> {
        let permit = self.output_budget.claim(data.len()).await;
        self.send_event(RCEvent::Output(self.channel_id, data, permit))
            .await
    }

    /// The same, for standard error and the like
    async fn error_output(&mut self, data: Bytes, ext: u32) -> Result<(), SshClientError> {
        let permit = self.output_budget.claim(data.len()).await;
        self.send_event(RCEvent::ExtendedData {
            channel: self.channel_id,
            data,
            ext,
            permit,
        })
        .await
    }

    async fn send_event(&mut self, event: RCEvent) -> Result<(), SshClientError> {
        self.events_tx
            .send(event)
            .await
            .map_err(|_| SshClientError::MpscError)
    }

    /// Tells the file gate what is about to run, and asks for the terminal it was holding.
    fn start_program(&mut self, subsystem: Option<&str>) {
        let held = self.files.as_mut().and_then(|files| files.start(subsystem));
        if let Some(request) = held {
            self.writer.send(ChannelOperation::RequestPty(request));
        }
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
            self.writer
                .send(ChannelOperation::Data(Bytes::from(relay.to_target)));
        }
        if !relay.to_client.is_empty() {
            self.output(Bytes::from(relay.to_client)).await?;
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
async fn next_message(running: &mut Option<Job>) -> Option<ChannelMsg> {
    match running {
        Some(job) => job.channel.wait().await,
        None => std::future::pending().await,
    }
}

impl Drop for SessionChannel {
    fn drop(&mut self) {
        let () = self.close();
        info!(channel=%self.channel_id, session=%self.session_id, "Closed");
    }
}
