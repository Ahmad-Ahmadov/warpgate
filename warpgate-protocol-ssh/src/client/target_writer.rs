//! Writes to a channel on the target from a task of its own.
//!
//! A write waits until the target has room for it, and a target that is writing only makes room
//! once its output has been read. A pump that waited for its own write would not be reading, so
//! a command that writes more than it reads would hang.

use russh::client::Msg;
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio_util::task::AbortOnDropHandle;

use crate::ChannelOperation;

/// Sends on a target channel, in the order asked, without making the caller wait.
///
/// The queue is unbounded because queueing must not wait. It holds no more than what the
/// channel's operation queue, which is unbounded too, would otherwise hold
pub struct TargetWriter {
    queue: UnboundedSender<ChannelOperation>,
    task: AbortOnDropHandle<()>,
}

impl TargetWriter {
    pub fn new(channel: ChannelWriteHalf<Msg>) -> Self {
        let (queue, operations) = unbounded_channel();
        let task = AbortOnDropHandle::new(tokio::spawn(write_to_target(channel, operations)));
        Self { queue, task }
    }

    /// One for a channel that is gone is dropped
    pub fn send(&self, operation: ChannelOperation) {
        let _ = self.queue.send(operation);
    }

    /// Closes the channel, behind what is queued for it, and waits until that was sent.
    ///
    /// What the target still writes is read and thrown away meanwhile, so that it can go on
    /// taking input. The wait also ends when the target closes the channel itself
    pub async fn close(&mut self, reader: &mut ChannelReadHalf) {
        self.send(ChannelOperation::Close);
        tokio::select! {
            _ = &mut self.task => {}
            () = async {
                while !matches!(reader.wait().await, Some(ChannelMsg::Close) | None) {}
            } => {}
        }
    }
}

/// Ends after a close, or once the connection to the target is gone
async fn write_to_target(
    channel: ChannelWriteHalf<Msg>,
    mut operations: UnboundedReceiver<ChannelOperation>,
) {
    while let Some(operation) = operations.recv().await {
        let sent = match operation {
            ChannelOperation::Data(data) => channel.data_bytes(data).await,
            ChannelOperation::ExtendedData { ext, data } => {
                channel.extended_data_bytes(ext, data).await
            }
            ChannelOperation::RequestPty(request) => {
                channel
                    .request_pty(
                        false,
                        &request.term,
                        request.col_width,
                        request.row_height,
                        request.pix_width,
                        request.pix_height,
                        &request.modes,
                    )
                    .await
            }
            ChannelOperation::ResizePty(request) => {
                channel
                    .window_change(
                        request.col_width,
                        request.row_height,
                        request.pix_width,
                        request.pix_height,
                    )
                    .await
            }
            ChannelOperation::RequestShell => channel.request_shell(true).await,
            ChannelOperation::RequestEnv(name, value) => channel.set_env(false, name, value).await,
            ChannelOperation::RequestExec(command) => channel.exec(true, command).await,
            ChannelOperation::RequestSubsystem(name) => channel.request_subsystem(true, name).await,
            ChannelOperation::RequestX11(request) => {
                channel
                    .request_x11(
                        false,
                        request.single_conection,
                        request.x11_auth_protocol,
                        request.x11_auth_cookie,
                        request.x11_screen_number,
                    )
                    .await
            }
            ChannelOperation::AgentForward => channel.agent_forward(false).await,
            ChannelOperation::Signal(signal) => channel.signal(signal).await,
            ChannelOperation::Eof => channel.eof().await,
            ChannelOperation::Close => {
                let _ = channel.close().await;
                break;
            }
            // Opening a channel and offering a console are not writes to it
            ChannelOperation::OpenShell
            | ChannelOperation::OpenDirectTCPIP(_)
            | ChannelOperation::OpenDirectStreamlocal(_)
            | ChannelOperation::OpenX11(..)
            | ChannelOperation::RequestConsole => Ok(()),
        };
        if sent.is_err() {
            break;
        }
    }
}
