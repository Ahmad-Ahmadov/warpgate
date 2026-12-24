use warpgate_common::SshControlRules;
use warpgate_core::control_policy::{AppliedControlPolicy, ControlSubject};

use super::*;

const HANDLE: u8 = 102;
/// Ids from here up are the gate's own in these tests.
const OWN_IDS: u32 = u32::MAX - 10_000;
const FILE: u32 = 0o100_644;
const LINK: u32 = 0o120_777;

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

fn renamed(id: u32, from: &str, to: &str) -> Vec<u8> {
    packet(
        RENAME,
        id,
        &[string(from.as_bytes()), string(to.as_bytes())],
    )
}

/// The target's answer to `REALPATH`.
fn leads_to(id: u32, path: &str) -> Vec<u8> {
    packet(
        NAME,
        id,
        &[number(1), string(path.as_bytes()), string(b""), number(0)],
    )
}

/// The target's answer to `LSTAT`, with a size and an owner ahead of the permissions.
fn attributes(id: u32, mode: u32) -> Vec<u8> {
    packet(
        ATTRS,
        id,
        &[
            number(ATTR_SIZE | ATTR_OWNER | ATTR_PERMISSIONS),
            number(0),
            number(12),
            number(1000),
            number(1000),
            number(mode),
        ],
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

/// A stand-in for the target: what it holds, and how it answers the gate's questions.
#[derive(Default, Clone, Copy)]
struct Target {
    /// What relative paths start from.
    home: &'static str,
    /// Files and directories.
    files: &'static [&'static str],
    /// Links, from where each is to where it points.
    links: &'static [(&'static str, &'static str)],
    /// `REALPATH` does not follow links, unlike OpenSSH's.
    leaves_links: bool,
    /// `REALPATH` fails for what does not exist, as old servers' does.
    old: bool,
}

impl Target {
    fn link(&self, path: &str) -> Option<&'static str> {
        self.links
            .iter()
            .find(|(from, _)| *from == path)
            .map(|&(_, to)| to)
    }

    fn exists(&self, path: &str) -> bool {
        path == "/" || self.files.contains(&path) || self.link(path).is_some()
    }

    fn walk(&self, path: &str, follow: bool) -> Option<String> {
        let absolute = match path {
            "." => self.home.to_owned(),
            path if path.starts_with('/') => path.to_owned(),
            path => format!("{}/{path}", self.home),
        };
        let mut walked = String::new();
        let mut parts = absolute.split('/').filter(|p| !p.is_empty()).peekable();
        while let Some(part) = parts.next() {
            walked = format!("{walked}/{part}");
            if follow && let Some(to) = self.link(&walked) {
                // A link into a directory that is not there leads nowhere.
                let parent = to.rsplit_once('/').map_or("/", |(parent, _)| parent);
                if !parent.is_empty() && !self.exists(parent) {
                    return None;
                }
                walked = to.to_owned();
            }
            // Every name but the last has to be there.
            if parts.peek().is_some() && !self.exists(&walked) {
                return None;
            }
        }
        if walked.is_empty() {
            walked.push('/');
        }
        Some(walked)
    }

    /// As the kernel looks a name up: links on the way are followed, the last one is not.
    fn lstat(&self, path: &str) -> Option<u32> {
        let (directory, name) = path.rsplit_once('/')?;
        let directory = self.walk(if directory.is_empty() { "/" } else { directory }, true)?;
        let path = format!("{}/{name}", directory.trim_end_matches('/'));
        if self.link(&path).is_some() {
            Some(LINK)
        } else {
            self.files.contains(&path.as_str()).then_some(FILE)
        }
    }

    /// The answer to a question of the gate's; `None` for a request of the client's.
    fn answer(&self, sent: &[u8]) -> Option<Vec<u8>> {
        let (&kind, rest) = sent.split_first()?;
        let mut fields = Fields(rest);
        let id = fields.u32().ok()?;
        if id < OWN_IDS || !matches!(kind, REALPATH | LSTAT) {
            return None;
        }
        let path = std::str::from_utf8(fields.string().ok()?).ok()?;
        let found = if kind == REALPATH {
            self.walk(path, !self.leaves_links)
                .filter(|found| !self.old || self.exists(found))
                .map(|found| leads_to(id, &found))
        } else {
            self.lstat(path).map(|mode| attributes(id, mode))
        };
        Some(found.unwrap_or_else(|| failed(id, STATUS_NO_SUCH_FILE)))
    }
}

/// Runs what the client sends through the gate, answering the gate's questions as `target`
/// would. What is returned is what reaches the target and the client.
fn run(gate: &mut SftpGate, target: &Target, data: &[u8]) -> Relay {
    let first = gate.client_sent(data).expect("followed");
    let mut seen = Relay {
        to_target: vec![],
        to_client: first.to_client,
    };
    let mut sent = first.to_target;
    loop {
        let mut answers = vec![];
        while let Some(packet) = next_packet(&mut sent, MAX_REQUEST).expect("framed") {
            match target.answer(&packet) {
                Some(answer) => answers.extend(answer),
                None => put_string(&mut seen.to_target, &packet),
            }
        }
        if answers.is_empty() {
            return seen;
        }
        let relay = gate.target_sent(&answers).expect("followed");
        seen.to_client.extend(relay.to_client);
        sent = relay.to_target;
    }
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

/// A gate with the greetings done and its first questions answered by `target`.
fn gate_on(
    rules: SshControlRules,
    mode: ControlPolicyMode,
    target: &Target,
) -> Result<SftpGate, SftpViolation> {
    let mut gate = SftpGate::new(controls(rules, mode), Uuid::new_v4(), Uuid::new_v4());
    let relay = gate.client_sent(&greeting(3))?;
    assert_eq!(relay.to_target, greeting(3));
    let relay = gate.target_sent(&version())?;
    assert_eq!(relay.to_client, version());
    let mut asked = relay.to_target;
    let mut answers = vec![];
    while let Some(packet) = next_packet(&mut asked, MAX_REQUEST)? {
        answers.extend(target.answer(&packet).expect("the gate's own"));
    }
    if !answers.is_empty() {
        assert!(!gate.idle());
        assert_eq!(gate.target_sent(&answers)?, Relay::default());
    }
    assert!(gate.idle());
    Ok(gate)
}

fn gate(rules: SshControlRules, mode: ControlPolicyMode) -> SftpGate {
    gate_on(rules, mode, &Target::default()).expect("ready")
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
        (5, renamed(5, "a", "b")),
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

const APP: Target = Target {
    home: "/srv/app",
    files: &[
        "/srv",
        "/srv/app",
        "/srv/app/notes",
        "/etc",
        "/etc/shadow",
        "/etc/passwd",
    ],
    links: &[("/srv/app/link", "/etc/shadow"), ("/srv/app/out", "/etc")],
    leaves_links: false,
    old: false,
};

#[test]
fn a_path_is_judged_by_where_it_leads_and_sent_that_way() {
    let mut gate = enforced(files(false, &["/srv/app"], &[]));

    let relay = run(&mut gate, &APP, &open(1, "notes", OPEN_FOR_READING));
    assert_eq!(relay.to_target, open(1, "/srv/app/notes", OPEN_FOR_READING));
    assert!(relay.to_client.is_empty());

    for (id, path) in [(2, "/srv/app/link"), (3, "out/passwd")] {
        let relay = run(&mut gate, &APP, &open(id, path, OPEN_FOR_READING));
        assert!(relay.to_target.is_empty(), "{path}");
        assert_eq!(status(&relay.to_client), (id, STATUS_PERMISSION_DENIED));
    }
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

    // Where it leads, in two pieces.
    let answer = leads_to(u32::MAX, "/srv/a");
    let (first, rest) = answer.split_at(3);
    assert_eq!(gate.target_sent(first).expect("followed"), Relay::default());
    let relay = gate.target_sent(rest).expect("resolved");
    let mut steps = about(LSTAT, u32::MAX, "/srv");
    steps.extend(about(LSTAT, u32::MAX - 1, "/srv/a"));
    assert_eq!(relay.to_target, steps);

    // What is there, answered in the other order.
    let relay = gate
        .target_sent(&attributes(u32::MAX - 1, FILE))
        .expect("followed");
    assert_eq!(relay, Relay::default());
    let relay = gate
        .target_sent(&attributes(u32::MAX, FILE))
        .expect("followed");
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

const KEPT: Target = Target {
    home: "/srv",
    files: &["/srv", "/srv/dir", "/srv/keep"],
    links: &[("/srv/dir/link", "/etc/shadow")],
    leaves_links: false,
    old: false,
};

#[test]
fn an_entry_is_judged_where_it_is() {
    let mut gate = gate_on(
        files(false, &["/srv"], &["/srv/keep"]),
        ControlPolicyMode::Enforce,
        &KEPT,
    )
    .expect("ready");
    // Removing a link removes the entry, not what it leads to.
    let relay = run(&mut gate, &KEPT, &about(REMOVE, 1, "dir/link"));
    assert_eq!(relay.to_target, about(REMOVE, 1, "/srv/dir/link"));

    // What holds a denied path stays where it is.
    let relay = run(&mut gate, &KEPT, &renamed(2, "/srv", "/srv/b"));
    assert!(relay.to_target.is_empty());
    assert_eq!(status(&relay.to_client), (2, STATUS_PERMISSION_DENIED));
}

#[test]
fn a_link_is_not_moved() {
    let mut gate = enforced(files(false, &["/srv"], &[]));
    let hardlink = packet(
        EXTENDED,
        2,
        &[
            string(b"hardlink@openssh.com"),
            string(b"/srv/dir/link"),
            string(b"/srv/dir/other"),
        ],
    );
    for (id, request) in [
        (1, renamed(1, "/srv/dir/link", "/srv/dir/other")),
        (2, hardlink),
    ] {
        let relay = run(&mut gate, &KEPT, &request);
        assert!(relay.to_target.is_empty(), "{id}");
        assert_eq!(status(&relay.to_client), (id, STATUS_OP_UNSUPPORTED));
    }
    // Onto a link is fine: it replaces the entry.
    let onto = renamed(3, "/srv/keep", "/srv/dir/link");
    assert_eq!(run(&mut gate, &KEPT, &onto).to_target, onto);
}

#[test]
fn a_new_file_is_judged_in_its_directory_and_a_dangling_link_refused() {
    let old = Target {
        files: &["/srv"],
        links: &[("/srv/link", "/srv/gone")],
        old: true,
        ..Default::default()
    };
    let mut gate = enforced(files(false, &["/srv"], &[]));
    let relay = run(&mut gate, &old, &open(1, "/srv/new", 0x1a));
    assert_eq!(relay.to_target, open(1, "/srv/new", 0x1a));

    let relay = run(&mut gate, &old, &open(2, "/srv/link", 0x1a));
    assert!(relay.to_target.is_empty());
    assert_eq!(status(&relay.to_client), (2, STATUS_OP_UNSUPPORTED));
}

#[test]
fn a_target_that_leaves_links_in_place_fails_closed() {
    let target = Target {
        leaves_links: true,
        ..APP
    };
    let mut gate = enforced(files(false, &["/srv/app"], &[]));
    let through = open(1, "/srv/app/out/passwd", OPEN_FOR_READING);
    let relay = run(&mut gate, &target, &through);
    assert!(relay.to_target.is_empty());
    assert_eq!(status(&relay.to_client), (1, STATUS_OP_UNSUPPORTED));

    // Nor can it say what a denied path through a link leads to.
    let denied = files(false, &[], &["/srv/app/out/passwd"]);
    assert!(gate_on(denied, ControlPolicyMode::Enforce, &target).is_err());
}

#[test]
fn what_a_denied_path_leads_to_is_denied_too() {
    let target = Target {
        files: &[
            "/srv",
            "/data",
            "/data/secret",
            "/data/other",
            "/var",
            "/run",
        ],
        links: &[("/srv/secret", "/data/secret"), ("/var/run", "/run")],
        ..Default::default()
    };
    let mut gate = gate_on(
        files(
            false,
            &[],
            &["/srv/secret", "/var/run/keys", "/var/run/app/secret"],
        ),
        ControlPolicyMode::Enforce,
        &target,
    )
    .expect("ready");

    for (id, request) in [
        (1, open(1, "/data/secret/key", OPEN_FOR_READING)),
        (2, about(REMOVE, 2, "/run/keys")),
        // The link itself, by the written path.
        (3, about(REMOVE, 3, "/srv/secret")),
        // Below a directory that is not there yet.
        (5, about(REMOVE, 5, "/run/app/secret")),
    ] {
        let relay = run(&mut gate, &target, &request);
        assert!(relay.to_target.is_empty(), "{id}");
        assert_eq!(status(&relay.to_client), (id, STATUS_PERMISSION_DENIED));
    }
    let allowed = open(4, "/data/other", OPEN_FOR_READING);
    assert_eq!(run(&mut gate, &target, &allowed).to_target, allowed);
}

#[test]
fn a_denied_path_whose_link_cannot_be_followed_ends_the_channel() {
    let target = Target {
        files: &["/srv"],
        links: &[("/srv/secret", "/nowhere/at/all")],
        ..Default::default()
    };
    let denied = files(false, &[], &["/srv/secret/key"]);
    assert!(gate_on(denied, ControlPolicyMode::Enforce, &target).is_err());
}

#[test]
fn a_resolved_path_that_could_be_read_two_ways_is_not_used() {
    let mut gate = enforced(files(false, &["/srv"], &[]));
    gate.client_sent(&about(STAT, 1, "x")).expect("followed");
    let relay = gate
        .target_sent(&leads_to(u32::MAX, "//srv/x"))
        .expect("followed");
    assert!(relay.to_target.is_empty());
    assert_eq!(status(&relay.to_client), (1, STATUS_FAILURE));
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
    let relay = run(&mut gate, &Target::default(), &write);
    assert_eq!(relay.to_target, write);
    assert!(relay.to_client.is_empty());

    // What it cannot follow it lets through, and stops looking.
    let junk = [0xff; 8];
    assert_eq!(gate.client_sent(&junk).expect("passed on").to_target, junk);
    assert_eq!(gate.client_sent(&junk).expect("passed on").to_target, junk);
    assert!(gate.idle());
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
