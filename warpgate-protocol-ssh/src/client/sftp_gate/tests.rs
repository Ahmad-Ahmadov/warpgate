use warpgate_common::SshControlRules;
use warpgate_core::control_policy::{AppliedControlPolicy, ControlSubject};

use super::*;

const HANDLE: u8 = 102;

fn string(value: &[u8]) -> Vec<u8> {
    let mut out = vec![];
    put_string(&mut out, value);
    out
}

/// A whole packet as it travels: length, type, id and the rest.
fn packet(kind: u8, id: u32, rest: &[Vec<u8>]) -> Vec<u8> {
    let mut body = vec![kind];
    body.extend_from_slice(&id.to_be_bytes());
    for part in rest {
        body.extend_from_slice(part);
    }
    string(&body)
}

fn number(value: u32) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

fn open(id: u32, path: &str, flags: u32) -> Vec<u8> {
    packet(
        OPEN,
        id,
        &[string(path.as_bytes()), number(flags), number(0)],
    )
}

fn about(kind: u8, id: u32, path: &str) -> Vec<u8> {
    packet(kind, id, &[string(path.as_bytes())])
}

/// The target's answer to `REALPATH`.
fn leads_to(id: u32, path: &str) -> Vec<u8> {
    packet(
        NAME,
        id,
        &[number(1), string(path.as_bytes()), string(b""), number(0)],
    )
}

fn failed(id: u32, code: u32) -> Vec<u8> {
    packet(STATUS, id, &[number(code), string(b""), string(b"")])
}

/// The code of the one status packet in `bytes`, with its request id.
fn status(bytes: &[u8]) -> (u32, u32) {
    let mut buffer = bytes.to_vec();
    let packet = next_packet(&mut buffer, MAX_REPLY)
        .expect("framed")
        .expect("whole");
    assert!(buffer.is_empty(), "one packet");
    assert_eq!(packet.first(), Some(&STATUS));
    let mut fields = Fields(packet.get(1..).expect("body"));
    (fields.u32().expect("id"), fields.u32().expect("code"))
}

fn files(read_only: bool, paths: &[&str], denied: &[&str]) -> SshControlRules {
    let owned = |list: &[&str]| list.iter().map(|&p| p.to_owned()).collect();
    SshControlRules {
        sftp: true,
        sftp_read_only: read_only,
        sftp_paths: owned(paths),
        sftp_denied_paths: owned(denied),
        ..Default::default()
    }
}

fn controls(rules: SshControlRules, mode: ControlPolicyMode) -> ConnectionControls {
    ConnectionControls::new(
        ControlSubject {
            user_id: Uuid::new_v4(),
            username: "user".into(),
            target_id: Uuid::new_v4(),
            target_name: "target".into(),
            account_id: None,
            account: None,
            posix_shell: true,
        },
        vec![AppliedControlPolicy {
            id: Uuid::new_v4(),
            name: "files".into(),
            mode,
            rules: Some(rules),
        }],
    )
}

fn greeting(version: u32) -> Vec<u8> {
    let mut body = vec![INIT];
    body.extend_from_slice(&version.to_be_bytes());
    string(&body)
}

fn version() -> Vec<u8> {
    let mut body = vec![VERSION];
    body.extend_from_slice(&3u32.to_be_bytes());
    string(&body)
}

/// A gate with the greetings done.
fn gate(rules: SshControlRules, mode: ControlPolicyMode) -> SftpGate {
    let mut gate = SftpGate::new(controls(rules, mode), Uuid::new_v4(), Uuid::new_v4());
    let relay = gate.client_sent(&greeting(3)).expect("greeted");
    assert_eq!(relay.to_target, greeting(3));
    let relay = gate.target_sent(&version()).expect("answered");
    assert_eq!(relay.to_client, version());
    gate
}

fn enforced(rules: SshControlRules) -> SftpGate {
    gate(rules, ControlPolicyMode::Enforce)
}

#[test]
fn reading_passes_and_writing_is_answered_here() {
    let mut gate = enforced(files(true, &[], &[]));
    let read = open(1, "/etc/hosts", OPEN_FOR_READING);
    let relay = gate.client_sent(&read).expect("followed");
    assert_eq!(relay.to_target, read);
    assert!(relay.to_client.is_empty());

    for (id, request) in [
        (2, open(2, "/tmp/x", 0x1a)),
        (
            3,
            packet(
                WRITE,
                3,
                &[string(b"h"), number(0), number(0), string(b"data")],
            ),
        ),
        (4, about(REMOVE, 4, "/tmp/x")),
        (5, packet(RENAME, 5, &[string(b"a"), string(b"b")])),
        (6, packet(MKDIR, 6, &[string(b"d"), number(0)])),
        (7, packet(FSETSTAT, 7, &[string(b"h"), number(0)])),
        (
            8,
            packet(
                EXTENDED,
                8,
                &[
                    string(b"posix-rename@openssh.com"),
                    string(b"a"),
                    string(b"b"),
                ],
            ),
        ),
    ] {
        let relay = gate.client_sent(&request).expect("followed");
        assert!(relay.to_target.is_empty(), "{id}");
        assert_eq!(status(&relay.to_client), (id, STATUS_PERMISSION_DENIED));
    }
    for (id, request) in [
        (9, packet(SYMLINK, 9, &[string(b"a"), string(b"b")])),
        (
            10,
            packet(EXTENDED, 10, &[string(b"something@example.com")]),
        ),
        (11, about(99, 11, "x")),
    ] {
        let relay = gate.client_sent(&request).expect("followed");
        assert!(relay.to_target.is_empty(), "{id}");
        assert_eq!(status(&relay.to_client), (id, STATUS_OP_UNSUPPORTED));
    }
}

#[test]
fn a_path_is_judged_by_where_it_leads_and_sent_that_way() {
    let mut gate = enforced(files(false, &["/srv/app"], &[]));

    let relay = gate
        .client_sent(&open(1, "notes", OPEN_FOR_READING))
        .expect("followed");
    assert_eq!(relay.to_target, about(REALPATH, u32::MAX, "notes"));
    assert!(relay.to_client.is_empty());
    let relay = gate
        .target_sent(&leads_to(u32::MAX, "/srv/app/notes"))
        .expect("resolved");
    assert_eq!(relay.to_target, open(1, "/srv/app/notes", OPEN_FOR_READING));
    assert!(relay.to_client.is_empty());

    // A link out of the allowed directory.
    gate.client_sent(&open(2, "/srv/app/link", OPEN_FOR_READING))
        .expect("followed");
    let relay = gate
        .target_sent(&leads_to(u32::MAX, "/etc/shadow"))
        .expect("resolved");
    assert!(relay.to_target.is_empty());
    assert_eq!(status(&relay.to_client), (2, STATUS_PERMISSION_DENIED));
}

#[test]
fn what_follows_waits_its_turn() {
    let mut gate = enforced(files(false, &["/srv"], &[]));
    let mut both = about(STAT, 1, "/srv/a");
    both.extend(packet(CLOSE, 2, &[string(b"h")]));
    // One byte at a time, as a channel may deliver it.
    let mut to_target = vec![];
    for byte in both {
        to_target.extend(gate.client_sent(&[byte]).expect("followed").to_target);
    }
    assert_eq!(to_target, about(REALPATH, u32::MAX, "/srv/a"));
    assert!(!gate.idle());

    let answer = leads_to(u32::MAX, "/srv/a");
    let (first, rest) = answer.split_at(3);
    assert_eq!(gate.target_sent(first).expect("followed"), Relay::default());
    let relay = gate.target_sent(rest).expect("resolved");
    let mut expected = about(STAT, 1, "/srv/a");
    expected.extend(packet(CLOSE, 2, &[string(b"h")]));
    assert_eq!(relay.to_target, expected);
    assert!(gate.idle());

    // The target's replies to the client go through as they are.
    let handle = packet(HANDLE, 1, &[string(b"h")]);
    assert_eq!(
        gate.target_sent(&handle).expect("followed").to_client,
        handle
    );
}

#[test]
fn an_entry_is_judged_where_it_is() {
    let mut gate = enforced(files(false, &["/srv"], &["/srv/keep"]));
    // Removing a link removes the entry, so its directory is what is resolved.
    let relay = gate
        .client_sent(&about(REMOVE, 1, "dir/link"))
        .expect("followed");
    assert_eq!(relay.to_target, about(REALPATH, u32::MAX, "dir"));
    let relay = gate
        .target_sent(&leads_to(u32::MAX, "/srv/dir"))
        .expect("resolved");
    assert_eq!(relay.to_target, about(REMOVE, 1, "/srv/dir/link"));

    // Renaming takes both paths, and what holds a denied path stays where it is.
    gate.client_sent(&packet(RENAME, 2, &[string(b"/srv"), string(b"/srv/b")]))
        .expect("followed");
    gate.target_sent(&leads_to(u32::MAX, "/"))
        .expect("first path");
    let relay = gate
        .target_sent(&leads_to(u32::MAX, "/srv"))
        .expect("second path");
    assert!(relay.to_target.is_empty());
    assert_eq!(status(&relay.to_client), (2, STATUS_PERMISSION_DENIED));
}

#[test]
fn a_new_file_is_judged_in_its_directory_and_a_dangling_link_refused() {
    let mut gate = enforced(files(false, &["/srv"], &[]));
    gate.client_sent(&open(1, "/srv/new", 0x1a))
        .expect("followed");
    // An old server cannot resolve what does not exist.
    let relay = gate
        .target_sent(&failed(u32::MAX, STATUS_NO_SUCH_FILE))
        .expect("followed");
    assert_eq!(relay.to_target, about(LSTAT, u32::MAX, "/srv/new"));
    let relay = gate
        .target_sent(&failed(u32::MAX, STATUS_NO_SUCH_FILE))
        .expect("followed");
    assert_eq!(relay.to_target, about(REALPATH, u32::MAX, "/srv"));
    let relay = gate
        .target_sent(&leads_to(u32::MAX, "/srv"))
        .expect("resolved");
    assert_eq!(relay.to_target, open(1, "/srv/new", 0x1a));

    // The same, but something is there: a link that leads nowhere yet.
    gate.client_sent(&open(2, "/srv/link", 0x1a))
        .expect("followed");
    gate.target_sent(&failed(u32::MAX, STATUS_NO_SUCH_FILE))
        .expect("followed");
    let relay = gate
        .target_sent(&packet(ATTRS, u32::MAX, &[number(0)]))
        .expect("followed");
    assert!(relay.to_target.is_empty());
    assert_eq!(status(&relay.to_client), (2, STATUS_OP_UNSUPPORTED));
}

#[test]
fn the_gates_own_ids_keep_clear_of_the_clients() {
    let mut gate = enforced(files(false, &["/srv"], &[]));
    gate.client_sent(&packet(CLOSE, u32::MAX, &[string(b"h")]))
        .expect("followed");
    let relay = gate
        .client_sent(&about(STAT, 1, "/srv/a"))
        .expect("followed");
    assert_eq!(relay.to_target, about(REALPATH, u32::MAX - 1, "/srv/a"));
    // The client's own reply still reaches it.
    let relay = gate.target_sent(&failed(u32::MAX, 0)).expect("followed");
    assert_eq!(relay.to_client, failed(u32::MAX, 0));
}

#[test]
fn monitoring_refuses_and_rewrites_nothing() {
    let mut gate = gate(files(true, &["/srv"], &[]), ControlPolicyMode::Monitor);
    let write = open(1, "x", 0x1a);
    let relay = gate.client_sent(&write).expect("followed");
    assert_eq!(relay.to_target, about(REALPATH, u32::MAX, "x"));
    let relay = gate
        .target_sent(&leads_to(u32::MAX, "/etc/x"))
        .expect("resolved");
    assert_eq!(relay.to_target, write);
    assert!(relay.to_client.is_empty());

    // What it cannot follow it lets through, and stops looking.
    let junk = [0xff; 8];
    assert_eq!(gate.client_sent(&junk).expect("passed on").to_target, junk);
    assert_eq!(gate.client_sent(&junk).expect("passed on").to_target, junk);
}

#[test]
fn a_stream_that_cannot_be_followed_ends_the_channel() {
    // An impossible size, and a second greeting.
    for junk in [vec![0xff; 8], greeting(3)] {
        let mut gate = enforced(files(true, &[], &[]));
        assert!(gate.client_sent(&junk).is_err(), "{junk:?}");
    }
    // A request id used twice.
    let mut gate = enforced(files(true, &[], &[]));
    let read = open(1, "x", OPEN_FOR_READING);
    gate.client_sent(&read).expect("first use");
    assert!(gate.client_sent(&read).is_err());
    // Only version 3 is understood.
    let rules = files(true, &[], &[]);
    let mut gate = SftpGate::new(
        controls(rules, ControlPolicyMode::Enforce),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    assert!(gate.client_sent(&greeting(2)).is_err());
}

#[test]
fn nothing_reaches_a_file_server_ahead_of_it() {
    let limited = controls(files(true, &[], &[]), ControlPolicyMode::Enforce);
    let channel = || FileChannel::new(&limited, Uuid::new_v4(), Uuid::new_v4()).expect("limited");

    let mut files_channel = channel();
    assert_eq!(
        files_channel.client_sent(b"early").expect("dropped"),
        Relay::default()
    );
    assert!(!files_channel.takes_extended_data());
    files_channel.start(Some("sftp"));
    // A later request cannot take the channel out from under the gate.
    files_channel.start(None);
    assert!(!files_channel.takes_extended_data());
    assert!(files_channel.client_eof());

    let mut shell = channel();
    shell.start(None);
    assert_eq!(shell.client_sent(b"ls").expect("passed").to_target, b"ls");

    let unlimited = controls(files(false, &[], &[]), ControlPolicyMode::Enforce);
    assert!(FileChannel::new(&unlimited, Uuid::new_v4(), Uuid::new_v4()).is_none());
}

fn terminal(columns: u32) -> PtyRequest {
    PtyRequest {
        term: "xterm".into(),
        col_width: columns,
        row_height: 24,
        pix_width: 0,
        pix_height: 0,
        modes: vec![],
    }
}

#[test]
fn a_file_server_gets_no_terminal() {
    let limited = controls(files(true, &[], &[]), ControlPolicyMode::Enforce);
    let channel = || FileChannel::new(&limited, Uuid::new_v4(), Uuid::new_v4()).expect("limited");

    let mut sftp = channel();
    assert!(sftp.request_pty(terminal(80)).is_none());
    assert!(sftp.start(Some("sftp")).is_none());
    assert!(sftp.request_pty(terminal(80)).is_none());
    assert!(sftp.resize_pty(terminal(100)).is_none());

    // Anything else gets it, at the size it has by then.
    let mut shell = channel();
    assert!(shell.request_pty(terminal(80)).is_none());
    assert!(shell.resize_pty(terminal(100)).is_none());
    assert_eq!(shell.start(None).map(|pty| pty.col_width), Some(100));
    assert!(shell.resize_pty(terminal(90)).is_some());

    let monitored = controls(files(true, &[], &[]), ControlPolicyMode::Monitor);
    let mut watched =
        FileChannel::new(&monitored, Uuid::new_v4(), Uuid::new_v4()).expect("limited");
    assert!(watched.request_pty(terminal(80)).is_some());
}
