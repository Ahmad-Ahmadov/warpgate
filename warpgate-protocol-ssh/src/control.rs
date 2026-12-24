//! The SSH side of command and query control: what each thing sent to a target asks for, in
//! the policies' terms.
//!
//! The decision is [`ConnectionControls`](warpgate_core::control_policy::ConnectionControls),
//! read once per connection and held by [`RemoteClient`](crate::RemoteClient), which asks it
//! before anything reaches the target. Every front end goes through that client, native SSH and
//! the browser terminal alike.

use warpgate_common::SshRequest;

use crate::ChannelOperation;

/// What `operation` asks the target to do, if policies have a say in it.
///
/// The match is total on purpose: a new operation has to be decided on here.
pub(crate) fn request_of(operation: &ChannelOperation) -> Option<SshRequest<'_>> {
    match operation {
        ChannelOperation::RequestShell => Some(SshRequest::Shell),
        ChannelOperation::RequestExec(command) => Some(SshRequest::Exec(command)),
        ChannelOperation::RequestSubsystem(name) => Some(SshRequest::Subsystem(name)),
        ChannelOperation::RequestEnv(name, _) => Some(SshRequest::Env(name)),
        ChannelOperation::RequestX11(_) | ChannelOperation::OpenX11(..) => Some(SshRequest::X11),
        ChannelOperation::AgentForward => Some(SshRequest::AgentForward),
        ChannelOperation::OpenDirectTCPIP(params) => Some(SshRequest::LocalForward {
            host: &params.host_to_connect,
            port: params.port_to_connect,
        }),
        ChannelOperation::OpenDirectStreamlocal(path) => Some(SshRequest::LocalSocketForward(path)),
        // Harmless on their own: a session channel runs nothing until one of the requests
        // above, and data only reaches something already started.
        ChannelOperation::OpenShell
        // Runs nothing itself: every line typed into it is decided on as a command.
        | ChannelOperation::RequestConsole
        | ChannelOperation::RequestPty(_)
        | ChannelOperation::ResizePty(_)
        | ChannelOperation::Data(_)
        | ChannelOperation::ExtendedData { .. }
        | ChannelOperation::Close
        | ChannelOperation::Eof
        | ChannelOperation::Signal(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use warpgate_common::SshRequestKind;

    use super::*;
    use crate::DirectTCPIPParams;

    #[test]
    fn everything_that_starts_something_on_the_target_is_decided_on() {
        let tcp = DirectTCPIPParams {
            host_to_connect: "db".into(),
            port_to_connect: 5432,
            originator_address: "127.0.0.1".into(),
            originator_port: 1,
        };
        for (operation, kind) in [
            (ChannelOperation::RequestShell, SshRequestKind::Shell),
            (
                ChannelOperation::RequestExec("id".into()),
                SshRequestKind::Exec,
            ),
            (
                ChannelOperation::RequestSubsystem("sftp".into()),
                SshRequestKind::Subsystem,
            ),
            (
                ChannelOperation::RequestEnv("LANG".into(), "C".into()),
                SshRequestKind::Env,
            ),
            (ChannelOperation::AgentForward, SshRequestKind::AgentForward),
            (
                ChannelOperation::OpenDirectTCPIP(tcp),
                SshRequestKind::LocalForward,
            ),
            (
                ChannelOperation::OpenDirectStreamlocal("/run/x".into()),
                SshRequestKind::LocalSocketForward,
            ),
        ] {
            assert_eq!(
                request_of(&operation).map(|request| request.kind()),
                Some(kind),
                "{operation:?}"
            );
        }
        for operation in [
            ChannelOperation::OpenShell,
            ChannelOperation::Data(Bytes::new()),
            ChannelOperation::Close,
        ] {
            assert_eq!(request_of(&operation), None, "{operation:?}");
        }
    }
}
