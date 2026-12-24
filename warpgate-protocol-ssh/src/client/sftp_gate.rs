//! Holds file transfer to the limits of the connection's control policies.
//!
//! SFTP (version 3, the one OpenSSH speaks) is a stream of length-prefixed packets: requests
//! from the client, each with an id, and replies from the target carrying the same id. The
//! gate sits between the two, so the target sees a request only once the policies allow it,
//! and nothing else of what is in the stream is changed.
//!
//! Path limits are judged on where a path leads, not on how it is written. Before a request
//! goes on, the gate asks the target to resolve its paths (`REALPATH`, under ids of its own)
//! and then sends the request with the resolved paths, so what was judged is what runs. This
//! trusts the target's `REALPATH` to follow links, as OpenSSH's does. A link that changes
//! between the two is not caught: the gate lets none be made, but renaming can move one.
//!
//! A file server started on a terminal would read other bytes than the gate saw, so a
//! channel that asks for one keeps it from the target until it is known what runs.
//!
//! A stream the gate cannot follow ends the channel. When the policies are only monitored,
//! it stops looking instead and passes everything on.

use std::collections::{HashSet, VecDeque};

use tracing::warn;
use uuid::Uuid;
use warpgate_common::{ControlPolicyMode, RuleRefusal, SftpAccess};
use warpgate_core::control_policy::ConnectionControls;

use crate::PtyRequest;

const INIT: u8 = 1;
const VERSION: u8 = 2;
const OPEN: u8 = 3;
const CLOSE: u8 = 4;
const READ: u8 = 5;
const WRITE: u8 = 6;
const LSTAT: u8 = 7;
const FSTAT: u8 = 8;
const SETSTAT: u8 = 9;
const FSETSTAT: u8 = 10;
const OPENDIR: u8 = 11;
const READDIR: u8 = 12;
const REMOVE: u8 = 13;
const MKDIR: u8 = 14;
const RMDIR: u8 = 15;
const REALPATH: u8 = 16;
const STAT: u8 = 17;
const RENAME: u8 = 18;
const READLINK: u8 = 19;
const SYMLINK: u8 = 20;
const STATUS: u8 = 101;
const NAME: u8 = 104;
const ATTRS: u8 = 105;
const EXTENDED: u8 = 200;

const STATUS_NO_SUCH_FILE: u32 = 2;
const STATUS_PERMISSION_DENIED: u32 = 3;
const STATUS_FAILURE: u32 = 4;
const STATUS_OP_UNSUPPORTED: u32 = 8;

/// The protocol version spoken. Others lay requests out differently.
const SPOKEN_VERSION: u32 = 3;
/// `SSH_FXF_READ` on its own: every other combination of flags writes.
const OPEN_FOR_READING: u32 = 1;

/// OpenSSH takes requests of up to 256 KiB.
const MAX_REQUEST: usize = 1 << 20;
const MAX_REPLY: usize = 4 << 20;
/// Of requests waiting while the paths of an earlier one are resolved.
const MAX_WAITING: usize = 16 << 20;
const MAX_UNANSWERED: usize = 1 << 16;

/// The stream is not SFTP the gate can follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub(crate) struct SftpViolation(pub &'static str);

const TRUNCATED: SftpViolation = SftpViolation("a packet that ends early");

/// What to send on after taking in some of the stream.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Relay {
    pub to_target: Vec<u8>,
    pub to_client: Vec<u8>,
}

/// The fields of a packet, read in order.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn u32(&mut self) -> Result<u32, SftpViolation> {
        let (value, rest) = self.0.split_first_chunk::<4>().ok_or(TRUNCATED)?;
        self.0 = rest;
        Ok(u32::from_be_bytes(*value))
    }

    fn string(&mut self) -> Result<&'a [u8], SftpViolation> {
        let length = self.u32()? as usize;
        let (value, rest) = self.0.split_at_checked(length).ok_or(TRUNCATED)?;
        self.0 = rest;
        Ok(value)
    }
}

/// Appends `value` behind its length: a string inside a packet, or a whole packet.
fn put_string(out: &mut Vec<u8>, value: &[u8]) {
    // Nothing here is longer than a packet, which is limited far below this.
    let length = u32::try_from(value.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(value);
}

/// Takes a whole packet off the front of `buffer`, without its length.
fn next_packet(buffer: &mut Vec<u8>, limit: usize) -> Result<Option<Vec<u8>>, SftpViolation> {
    let Some(length) = buffer.first_chunk::<4>() else {
        return Ok(None);
    };
    let length = u32::from_be_bytes(*length) as usize;
    if length == 0 || length > limit {
        return Err(SftpViolation("a packet of an impossible size"));
    }
    if buffer.len() < 4 + length {
        return Ok(None);
    }
    let rest = buffer.split_off(4 + length);
    let mut packet = std::mem::replace(buffer, rest);
    packet.drain(..4);
    Ok(Some(packet))
}

/// Tells the client that its request `id` failed.
fn reply_status(relay: &mut Relay, id: u32, code: u32, message: &str) {
    let mut packet = vec![STATUS];
    packet.extend_from_slice(&id.to_be_bytes());
    packet.extend_from_slice(&code.to_be_bytes());
    put_string(&mut packet, message.as_bytes());
    put_string(&mut packet, b"");
    put_string(&mut relay.to_client, &packet);
}

/// The directory a path is in and its name there; `None` for one that names no entry of a
/// directory: `/`, `.`, `..`, or ending in a slash.
fn split(path: &[u8]) -> Option<(&[u8], &[u8])> {
    let (directory, name) = match path.iter().rposition(|&b| b == b'/') {
        Some(0) => path.split_at(1),
        Some(at) => {
            let (directory, name) = path.split_at(at);
            (directory, name.get(1..).unwrap_or_default())
        }
        None => (&b"."[..], path),
    };
    (!matches!(name, b"" | b"." | b"..")).then_some((directory, name))
}

fn join(directory: &[u8], name: &[u8]) -> Vec<u8> {
    let mut path = directory.to_vec();
    if path.last() != Some(&b'/') {
        path.push(b'/');
    }
    path.extend_from_slice(name);
    path
}

/// Which file an operation on a path is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// What the path leads to, through any links.
    Target,
    /// The directory entry itself, which may be a link.
    Entry,
}

struct PathArgument {
    name: Vec<u8>,
    reach: Reach,
    access: SftpAccess,
}

struct Request {
    id: u32,
    /// For the audit log.
    operation: &'static str,
    /// What it does apart from to its paths, if that is limited at all.
    access: Option<SftpAccess>,
    /// The packet up to its first path, the paths, and what follows them.
    head: Vec<u8>,
    paths: Vec<PathArgument>,
    tail: Vec<u8>,
}

impl Request {
    fn parse(packet: &[u8]) -> Result<Self, SftpViolation> {
        use Reach::{Entry, Target};
        use SftpAccess::{Other, Read, Replace, Write};

        let (&kind, rest) = packet.split_first().ok_or(TRUNCATED)?;
        let mut fields = Fields(rest);
        let id = fields.u32()?;
        let mut access = None;
        let (mut operation, paths): (&'static str, &[(Reach, SftpAccess)]) = match kind {
            // On a handle from a request that was judged, or only resolving a name, every
            // use of which is judged.
            CLOSE | READ | FSTAT | READDIR | REALPATH => ("", &[]),
            WRITE => {
                access = Some(Write);
                ("write", &[])
            }
            FSETSTAT => {
                access = Some(Write);
                ("change", &[])
            }
            OPEN => ("read", &[(Target, Read)]),
            LSTAT => ("stat", &[(Entry, Read)]),
            STAT => ("stat", &[(Target, Read)]),
            SETSTAT => ("change", &[(Target, Write)]),
            OPENDIR => ("list", &[(Target, Read)]),
            READLINK => ("read link", &[(Entry, Read)]),
            REMOVE | RMDIR => ("remove", &[(Entry, Replace)]),
            MKDIR => ("create directory", &[(Entry, Write)]),
            RENAME => ("rename", &[(Entry, Replace), (Entry, Replace)]),
            SYMLINK => {
                access = Some(Other);
                ("make a symbolic link", &[])
            }
            INIT => return Err(SftpViolation("a second greeting")),
            EXTENDED => match fields.string()? {
                b"posix-rename@openssh.com" => ("rename", &[(Entry, Replace), (Entry, Replace)]),
                b"hardlink@openssh.com" => ("link", &[(Entry, Write), (Entry, Write)]),
                b"lsetstat@openssh.com" => ("change", &[(Entry, Write)]),
                b"statvfs@openssh.com" => ("stat", &[(Target, Read)]),
                b"fsync@openssh.com" | b"copy-data" => {
                    access = Some(Write);
                    ("write", &[])
                }
                b"fstatvfs@openssh.com"
                | b"limits@openssh.com"
                | b"expand-path@openssh.com"
                | b"home-directory"
                | b"users-groups-by-id@openssh.com" => ("", &[]),
                _ => {
                    access = Some(Other);
                    ("unknown operation", &[])
                }
            },
            _ => {
                access = Some(Other);
                ("unknown operation", &[])
            }
        };
        let head = packet
            .get(..packet.len() - fields.0.len())
            .unwrap_or_default()
            .to_vec();
        let mut paths = paths
            .iter()
            .map(|&(reach, access)| {
                Ok(PathArgument {
                    name: fields.string()?.to_vec(),
                    reach,
                    access,
                })
            })
            .collect::<Result<Vec<_>, SftpViolation>>()?;
        if kind == OPEN
            && Fields(fields.0).u32()? != OPEN_FOR_READING
            && let Some(path) = paths.first_mut()
        {
            path.access = Write;
            operation = "write";
        }
        Ok(Self {
            id,
            operation,
            access,
            head,
            paths,
            tail: fields.0.to_vec(),
        })
    }

    /// The packet with `paths` in place of the ones it named.
    fn with_paths(&self, paths: &[Vec<u8>]) -> Vec<u8> {
        let mut packet = self.head.clone();
        for path in paths {
            put_string(&mut packet, path);
        }
        packet.extend_from_slice(&self.tail);
        packet
    }

    /// What is done to which paths, for the audit log.
    fn describe(&self) -> String {
        let paths = self
            .paths
            .iter()
            .map(|path| String::from_utf8_lossy(&path.name))
            .collect::<Vec<_>>()
            .join(" -> ");
        format!("{} {paths}", self.operation)
            .trim_end()
            .chars()
            .take(1024)
            .collect()
    }
}

/// What the gate is asking the target about a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Where the whole path leads.
    Whole,
    /// Whether one that leads nowhere exists at all, as a link does.
    Dangling,
    /// Where its directory leads, to which its name is then added.
    Directory,
}

/// A request held while its paths are resolved.
struct Resolving {
    request: Request,
    packet: Vec<u8>,
    resolved: Vec<Vec<u8>>,
    step: Step,
    /// Of the gate's own request to the target.
    id: u32,
}

/// What the target said to the gate.
enum Answer {
    Path(Vec<u8>),
    Attributes,
    Status(u32),
}

impl Answer {
    fn parse(packet: &[u8]) -> Result<Self, SftpViolation> {
        let (&kind, rest) = packet.split_first().ok_or(TRUNCATED)?;
        let mut fields = Fields(rest);
        fields.u32()?;
        let unexpected = SftpViolation("an unexpected answer from the target");
        match kind {
            NAME => {
                if fields.u32()? != 1 {
                    return Err(unexpected);
                }
                Ok(Self::Path(fields.string()?.to_vec()))
            }
            ATTRS => Ok(Self::Attributes),
            STATUS => Ok(Self::Status(fields.u32()?)),
            _ => Err(unexpected),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Waiting for the client's greeting.
    Greeting,
    /// Waiting for the target's answer to it.
    Version,
    Ready,
}

pub(crate) struct SftpGate {
    controls: ConnectionControls,
    session_id: Uuid,
    channel_id: Uuid,
    phase: Phase,
    /// Not yet a whole packet.
    from_client: Vec<u8>,
    from_target: Vec<u8>,
    waiting: VecDeque<Vec<u8>>,
    waiting_bytes: usize,
    resolving: Option<Resolving>,
    /// Ids of the client's requests that the target has not answered.
    unanswered: HashSet<u32>,
    /// Refusals without a path already recorded: one transfer repeats them for every block.
    recorded: HashSet<(Uuid, &'static str)>,
    /// Only monitoring, and the stream stopped making sense.
    gave_up: bool,
}

impl SftpGate {
    pub fn new(controls: ConnectionControls, session_id: Uuid, channel_id: Uuid) -> Self {
        Self {
            controls,
            session_id,
            channel_id,
            phase: Phase::Greeting,
            from_client: vec![],
            from_target: vec![],
            waiting: VecDeque::new(),
            waiting_bytes: 0,
            resolving: None,
            unanswered: HashSet::new(),
            recorded: HashSet::new(),
            gave_up: false,
        }
    }

    fn enforcing(&self) -> bool {
        self.controls.enforces_sftp_limits()
    }

    /// Nothing from the client is being held back.
    pub fn idle(&self) -> bool {
        self.resolving.is_none() && self.waiting.is_empty()
    }

    pub fn client_sent(&mut self, data: &[u8]) -> Result<Relay, SftpViolation> {
        let mut relay = Relay::default();
        if self.gave_up {
            relay.to_target = data.to_vec();
            return Ok(relay);
        }
        self.from_client.extend_from_slice(data);
        let taken = self.take_requests().and_then(|()| self.advance(&mut relay));
        self.settle(taken, relay)
    }

    pub fn target_sent(&mut self, data: &[u8]) -> Result<Relay, SftpViolation> {
        let mut relay = Relay::default();
        if self.gave_up {
            relay.to_client = data.to_vec();
            return Ok(relay);
        }
        self.from_target.extend_from_slice(data);
        let taken = self
            .take_replies(&mut relay)
            .and_then(|()| self.advance(&mut relay));
        self.settle(taken, relay)
    }

    fn settle(
        &mut self,
        taken: Result<(), SftpViolation>,
        mut relay: Relay,
    ) -> Result<Relay, SftpViolation> {
        match taken {
            Ok(()) => Ok(relay),
            Err(violation) if self.enforcing() => Err(violation),
            Err(violation) => {
                warn!(channel=%self.channel_id, %violation, "Command control stops watching this file transfer");
                self.give_up(&mut relay);
                Ok(relay)
            }
        }
    }

    /// Passes on everything held, in the order it came.
    fn give_up(&mut self, relay: &mut Relay) {
        self.gave_up = true;
        if let Some(resolving) = self.resolving.take() {
            put_string(&mut relay.to_target, &resolving.packet);
        }
        for packet in self.waiting.drain(..) {
            put_string(&mut relay.to_target, &packet);
        }
        self.waiting_bytes = 0;
        relay.to_target.append(&mut self.from_client);
        relay.to_client.append(&mut self.from_target);
    }

    fn take_requests(&mut self) -> Result<(), SftpViolation> {
        while let Some(packet) = next_packet(&mut self.from_client, MAX_REQUEST)? {
            self.waiting_bytes += packet.len();
            self.waiting.push_back(packet);
            if self.waiting_bytes > MAX_WAITING {
                return Err(SftpViolation("too much sent ahead"));
            }
        }
        Ok(())
    }

    fn take_replies(&mut self, relay: &mut Relay) -> Result<(), SftpViolation> {
        while let Some(packet) = next_packet(&mut self.from_target, MAX_REPLY)? {
            self.reply(&packet, relay)?;
        }
        Ok(())
    }

    /// Deals with the requests waiting, until one needs the target first.
    fn advance(&mut self, relay: &mut Relay) -> Result<(), SftpViolation> {
        while self.resolving.is_none() && self.phase != Phase::Version {
            let Some(packet) = self.waiting.pop_front() else {
                break;
            };
            self.waiting_bytes = self.waiting_bytes.saturating_sub(packet.len());
            if self.phase == Phase::Greeting {
                self.greet(&packet, relay)?;
            } else {
                self.request(packet, relay)?;
            }
        }
        Ok(())
    }

    fn greet(&mut self, packet: &[u8], relay: &mut Relay) -> Result<(), SftpViolation> {
        let version = match packet.split_first() {
            Some((&INIT, rest)) => Fields(rest).u32().ok(),
            _ => None,
        };
        let understood = version.is_some_and(|version| version >= SPOKEN_VERSION);
        if self.enforcing() {
            if !understood {
                return Err(SftpViolation("no greeting for SFTP version 3"));
            }
            // Asking for the version that is understood, and for nothing else.
            let mut greeting = vec![INIT];
            greeting.extend_from_slice(&SPOKEN_VERSION.to_be_bytes());
            put_string(&mut relay.to_target, &greeting);
        } else {
            put_string(&mut relay.to_target, packet);
            if !understood {
                return Err(SftpViolation("no greeting for SFTP version 3"));
            }
        }
        self.phase = Phase::Version;
        Ok(())
    }

    fn request(&mut self, packet: Vec<u8>, relay: &mut Relay) -> Result<(), SftpViolation> {
        let request = match Request::parse(&packet) {
            Ok(request) => request,
            Err(violation) => {
                if !self.enforcing() {
                    put_string(&mut relay.to_target, &packet);
                }
                return Err(violation);
            }
        };
        // The target would cut such a path short at the NUL.
        if request.paths.iter().any(|path| path.name.contains(&0)) {
            return self.judge(&request, &packet, None, Some(SftpAccess::Other), relay);
        }
        // What is refused whatever the paths are needs no look at the target.
        let unconditional = request
            .paths
            .iter()
            .map(|path| (path.access, None))
            .collect::<Vec<_>>();
        let refused_anyway = self
            .controls
            .file_refusals(&unconditional)
            .iter()
            .any(|(policy, _)| policy.mode == ControlPolicyMode::Enforce);
        if !request.paths.is_empty() && !refused_anyway && self.controls.limits_sftp_paths() {
            let resolving = Resolving {
                request,
                packet,
                resolved: vec![],
                step: Step::Whole,
                id: 0,
            };
            return self.resolve_next(resolving, relay);
        }
        self.judge(&request, &packet, None, None, relay)
    }

    /// Passes `request` on, or answers it in the target's place. `resolved` are its paths as
    /// the target resolved them; `instead` judges it as that, whatever it says it does.
    fn judge(
        &mut self,
        request: &Request,
        packet: &[u8],
        resolved: Option<&[Vec<u8>]>,
        instead: Option<SftpAccess>,
        relay: &mut Relay,
    ) -> Result<(), SftpViolation> {
        let checks: Vec<(SftpAccess, Option<&[u8]>)> = match instead {
            Some(access) => vec![(access, None)],
            None => request
                .access
                .map(|access| (access, None))
                .into_iter()
                .chain(request.paths.iter().enumerate().map(|(index, path)| {
                    let resolved = resolved.and_then(|paths| paths.get(index));
                    (path.access, resolved.map(Vec::as_slice))
                }))
                .collect(),
        };
        let mut refused = None;
        for (policy, why) in self.controls.file_refusals(&checks) {
            if policy.mode == ControlPolicyMode::Enforce {
                refused = Some((policy.name.clone(), why));
            }
            if !request.paths.is_empty() || self.recorded.insert((policy.id, request.operation)) {
                self.controls.record_file_refusal(
                    self.session_id,
                    self.channel_id,
                    request.describe(),
                    policy,
                );
            }
        }
        if let Some((policy, why)) = refused {
            let code = if why == RuleRefusal::SftpUnsupported {
                STATUS_OP_UNSUPPORTED
            } else {
                STATUS_PERMISSION_DENIED
            };
            let message = format!("The Warpgate policy \"{policy}\" does not allow this: {why}.");
            reply_status(relay, request.id, code, &message);
            return Ok(());
        }
        match resolved {
            // What was judged is what runs.
            Some(paths) if self.enforcing() => {
                let packet = request.with_paths(paths);
                self.forward(request.id, &packet, relay)
            }
            _ => self.forward(request.id, packet, relay),
        }
    }

    fn forward(&mut self, id: u32, packet: &[u8], relay: &mut Relay) -> Result<(), SftpViolation> {
        put_string(&mut relay.to_target, packet);
        if !self.unanswered.insert(id) || self.unanswered.len() > MAX_UNANSWERED {
            return Err(SftpViolation("request ids used twice, or too many at once"));
        }
        Ok(())
    }

    /// Asks about the next path still to resolve, or judges the request once none is left.
    fn resolve_next(
        &mut self,
        resolving: Resolving,
        relay: &mut Relay,
    ) -> Result<(), SftpViolation> {
        let Some(path) = resolving.request.paths.get(resolving.resolved.len()) else {
            let Resolving {
                request,
                packet,
                resolved,
                ..
            } = resolving;
            return self.judge(&request, &packet, Some(&resolved), None, relay);
        };
        let step = if path.reach == Reach::Entry && split(&path.name).is_some() {
            Step::Directory
        } else {
            Step::Whole
        };
        self.ask(resolving, step, relay);
        Ok(())
    }

    fn ask(&mut self, mut resolving: Resolving, step: Step, relay: &mut Relay) {
        let path = current_path(&resolving);
        let (kind, about) = match step {
            Step::Whole => (REALPATH, path),
            Step::Dangling => (LSTAT, path),
            Step::Directory => (
                REALPATH,
                split(path).map_or(path, |(directory, _)| directory),
            ),
        };
        // An id none of the client's unanswered requests has.
        let mut id = u32::MAX;
        while self.unanswered.contains(&id) {
            id -= 1;
        }
        let mut packet = vec![kind];
        packet.extend_from_slice(&id.to_be_bytes());
        put_string(&mut packet, about);
        put_string(&mut relay.to_target, &packet);
        resolving.step = step;
        resolving.id = id;
        self.resolving = Some(resolving);
    }

    fn reply(&mut self, packet: &[u8], relay: &mut Relay) -> Result<(), SftpViolation> {
        let (&kind, rest) = packet.split_first().ok_or(TRUNCATED)?;
        // The id of the request answered, or the version in the answer to the greeting.
        let number = Fields(rest).u32()?;
        match self.phase {
            Phase::Greeting => {
                put_string(&mut relay.to_client, packet);
                Err(SftpViolation("the target spoke first"))
            }
            Phase::Version => {
                put_string(&mut relay.to_client, packet);
                if kind != VERSION || number != SPOKEN_VERSION {
                    return Err(SftpViolation("the target does not speak SFTP version 3"));
                }
                self.phase = Phase::Ready;
                Ok(())
            }
            Phase::Ready => {
                let Some(resolving) = self.resolving.take_if(|resolving| resolving.id == number)
                else {
                    self.unanswered.remove(&number);
                    put_string(&mut relay.to_client, packet);
                    return Ok(());
                };
                match Answer::parse(packet) {
                    Ok(answer) => self.resolved(resolving, answer, relay),
                    Err(violation) => {
                        if !self.enforcing() {
                            put_string(&mut relay.to_target, &resolving.packet);
                        }
                        Err(violation)
                    }
                }
            }
        }
    }

    fn resolved(
        &mut self,
        mut resolving: Resolving,
        answer: Answer,
        relay: &mut Relay,
    ) -> Result<(), SftpViolation> {
        let path = current_path(&resolving);
        let name = split(path).map(|(_, name)| name.to_vec());
        match (resolving.step, answer) {
            (Step::Whole | Step::Directory, Answer::Path(found)) => {
                let found = match name {
                    Some(name) if resolving.step == Step::Directory => join(&found, &name),
                    _ => found,
                };
                // Limits are on absolute paths; anything else could match nothing denied.
                if !found.starts_with(b"/") {
                    return self.unresolved(&resolving, STATUS_FAILURE, relay);
                }
                resolving.resolved.push(found);
                self.resolve_next(resolving, relay)
            }
            (Step::Whole, Answer::Status(STATUS_NO_SUCH_FILE)) => {
                self.ask(resolving, Step::Dangling, relay);
                Ok(())
            }
            // It exists, so it is a link that leads nowhere yet: writing to it would write
            // wherever it points.
            (Step::Dangling, Answer::Attributes) => self.judge(
                &resolving.request,
                &resolving.packet,
                None,
                Some(SftpAccess::Other),
                relay,
            ),
            (Step::Dangling, Answer::Status(STATUS_NO_SUCH_FILE)) if name.is_some() => {
                self.ask(resolving, Step::Directory, relay);
                Ok(())
            }
            (_, Answer::Status(code)) if code != 0 => self.unresolved(&resolving, code, relay),
            _ => self.unresolved(&resolving, STATUS_FAILURE, relay),
        }
    }

    /// The target could not say where a path leads, so it is not sent the request.
    fn unresolved(
        &mut self,
        resolving: &Resolving,
        code: u32,
        relay: &mut Relay,
    ) -> Result<(), SftpViolation> {
        if self.enforcing() {
            reply_status(
                relay,
                resolving.request.id,
                code,
                "Warpgate could not resolve the path on the target.",
            );
            Ok(())
        } else {
            self.forward(resolving.request.id, &resolving.packet, relay)
        }
    }
}

/// The path being resolved, as the client wrote it.
fn current_path(resolving: &Resolving) -> &[u8] {
    resolving
        .request
        .paths
        .get(resolving.resolved.len())
        .map(|path| path.name.as_slice())
        .filter(|path| !path.is_empty())
        .unwrap_or(b".")
}

/// What runs on a session channel.
enum Program {
    Nothing,
    Sftp(Box<SftpGate>),
    Other,
}

/// File transfer limits on one session channel.
pub(crate) struct FileChannel {
    controls: ConnectionControls,
    session_id: Uuid,
    channel_id: Uuid,
    program: Program,
    /// The terminal the client asked for, until it is known what runs.
    pty: Option<PtyRequest>,
    /// The client's end of file, waiting behind requests that are held.
    eof_held: bool,
}

impl FileChannel {
    /// `None` when no policy limits file transfer on the connection.
    pub fn new(controls: &ConnectionControls, session_id: Uuid, channel_id: Uuid) -> Option<Self> {
        controls.limits_sftp().then(|| Self {
            controls: controls.clone(),
            session_id,
            channel_id,
            program: Program::Nothing,
            pty: None,
            eof_held: false,
        })
    }

    /// The channel is asked to run something: a subsystem, or (`None`) a shell or command.
    /// A channel runs one thing, so only the first request says what. Returns the held
    /// terminal if it has to be asked for before this request goes to the target.
    pub fn start(&mut self, subsystem: Option<&str>) -> Option<PtyRequest> {
        if !matches!(self.program, Program::Nothing) {
            return None;
        }
        if subsystem == Some("sftp") {
            self.program = Program::Sftp(Box::new(SftpGate::new(
                self.controls.clone(),
                self.session_id,
                self.channel_id,
            )));
            self.pty = None;
            return None;
        }
        self.program = Program::Other;
        self.pty.take()
    }

    /// The terminal to ask the target for now, if any. It is held while nothing runs, and a
    /// file server gets none.
    pub fn request_pty(&mut self, request: PtyRequest) -> Option<PtyRequest> {
        if !self.controls.enforces_sftp_limits() {
            return Some(request);
        }
        match self.program {
            Program::Nothing => {
                self.pty = Some(request);
                None
            }
            Program::Sftp(_) => None,
            Program::Other => Some(request),
        }
    }

    /// As [`Self::request_pty`], for a new size of the terminal.
    pub fn resize_pty(&mut self, size: PtyRequest) -> Option<PtyRequest> {
        if !self.controls.enforces_sftp_limits() || matches!(self.program, Program::Other) {
            return Some(size);
        }
        if let Some(held) = &mut self.pty {
            held.col_width = size.col_width;
            held.row_height = size.row_height;
            held.pix_width = size.pix_width;
            held.pix_height = size.pix_height;
        }
        None
    }

    pub fn client_sent(&mut self, data: &[u8]) -> Result<Relay, SftpViolation> {
        match &mut self.program {
            Program::Sftp(gate) => gate.client_sent(data),
            // Sent ahead of asking for anything: a file server started next could read it
            // without the gate having seen it.
            Program::Nothing if self.controls.enforces_sftp_limits() => {
                warn!(channel=%self.channel_id, "Dropping data sent before anything runs on the channel");
                Ok(Relay::default())
            }
            _ => Ok(Relay {
                to_target: data.to_vec(),
                ..Default::default()
            }),
        }
    }

    pub fn target_sent(&mut self, data: &[u8]) -> Result<Relay, SftpViolation> {
        match &mut self.program {
            Program::Sftp(gate) => gate.target_sent(data),
            _ => Ok(Relay {
                to_client: data.to_vec(),
                ..Default::default()
            }),
        }
    }

    /// SFTP has no extended data, so none goes to a file server.
    pub fn takes_extended_data(&self) -> bool {
        matches!(self.program, Program::Other) || !self.controls.enforces_sftp_limits()
    }

    /// Whether the client's end of file can go on now; if not, [`Self::take_eof`] says when.
    pub fn client_eof(&mut self) -> bool {
        self.eof_held = matches!(&self.program, Program::Sftp(gate) if !gate.idle());
        !self.eof_held
    }

    pub fn take_eof(&mut self) -> bool {
        let due = self.eof_held && matches!(&self.program, Program::Sftp(gate) if gate.idle());
        if due {
            self.eof_held = false;
        }
        due
    }
}

#[cfg(test)]
mod tests;
