//! Command and query control rules: what a connection may *do* once it is allowed to start.
//!
//! One set of rules is stored on a control policy (`control_policies`). Here are the data and
//! the answer to "does this rule set allow this request". Which policies cover a connection
//! and how several combine is `warpgate_core::control_policy`; the SSH side that enforces the
//! answer is `warpgate_protocol_ssh`.
//!
//! * Whatever a rule set does not allow is refused: `{}` allows signing in and nothing else.
//! * A command listed exactly, byte for byte, is allowed or denied without being read.
//!   Anything more (patterns, pipes, sudo, denied programs) needs the command to be read as
//!   a POSIX shell would read it, which only `shell_command` does: what it does not
//!   understand is refused, and what it does is forwarded in one canonical form. That needs
//!   the target to be marked as having a POSIX shell.
//! * Where a command can be read, the denied list is also held against its words, so writing
//!   one differently does not get past it, nor past the list of another policy.
//! * Unknown fields and versions are errors, so rules written by a newer server are not
//!   half-understood by an older one: they are unreadable, and unreadable rules allow nothing.

use std::fmt;

use poem_openapi::{Enum, Object};
use serde::{Deserialize, Serialize};

use crate::shell_command::{Stars, parse_pattern_words};
use crate::{CommandLine, ShellOperator, ShellRefusal, parse_command_line};

/// The only rule format there is.
pub const CONTROL_RULES_VERSION: u32 = 1;

pub const MAX_CONTROL_COMMANDS: usize = 200;
pub const MAX_CONTROL_COMMAND_LENGTH: usize = 4096;
pub const MAX_CONTROL_ENV_NAMES: usize = 100;
pub const MAX_CONTROL_ENV_NAME_LENGTH: usize = 256;
pub const MAX_CONTROL_PATHS: usize = 100;

/// What kind of target a control policy restricts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[oai(rename = "ControlPolicyKind")]
pub enum ControlPolicyKind {
    #[oai(rename = "ssh")]
    Ssh,
    /// PostgreSQL and MySQL targets.
    #[oai(rename = "database")]
    Database,
}

impl ControlPolicyKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ssh => "ssh",
            Self::Database => "database",
        }
    }

    pub fn from_stored(value: &str) -> Self {
        match value {
            "database" => Self::Database,
            _ => Self::Ssh,
        }
    }
}

/// What a control policy does about a request its rules do not allow.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[oai(rename = "ControlPolicyMode")]
pub enum ControlPolicyMode {
    /// Refuse it.
    #[default]
    #[oai(rename = "enforce")]
    Enforce,
    /// Let it through, and record that enforcing would have refused it.
    #[oai(rename = "monitor")]
    Monitor,
}

impl ControlPolicyMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Enforce => "enforce",
            Self::Monitor => "monitor",
        }
    }

    /// Anything this server does not know is enforced.
    pub fn from_stored(value: &str) -> Self {
        match value {
            "monitor" => Self::Monitor,
            _ => Self::Enforce,
        }
    }
}

/// Which commands may be run on their own (`ssh host command`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[oai(rename = "SshExecMode")]
pub enum SshExecMode {
    #[oai(rename = "any")]
    Any,
    #[default]
    #[oai(rename = "none")]
    None,
    /// Only the listed ones.
    #[oai(rename = "list")]
    List,
}

/// Programs that run other programs as another user. Behind them a deny list or a pattern
/// would be checking the wrong command, so only `sudo -n` is understood.
const PRIVILEGED: &[&str] = &["doas", "pkexec", "run0", "su", "sudo", "sudoedit"];

fn basename(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

fn is_privileged(program: &str) -> bool {
    PRIVILEGED.contains(&basename(program))
}

/// A command without the `sudo`, `doas` and the like it is run under (with `-n` and `--`),
/// and whether there was one.
fn without_privilege(words: &[String]) -> (bool, &[String]) {
    let Some((program, mut rest)) = words.split_first() else {
        return (false, words);
    };
    if !is_privileged(program) {
        return (false, words);
    }
    for flag in ["-n", "--"] {
        if let Some((first, after)) = rest.split_first()
            && first == flag
        {
            rest = after;
        }
    }
    (true, rest)
}

/// Whether running `words` is running the `denied` command. One denied on its own is denied
/// under sudo as well; one denied under sudo stays allowed without it. The program is told
/// apart by its basename, as `denied_programs` and the privileged-program list already are, so
/// writing it by another path does not get past it.
fn same_command(denied: &[String], words: &[String]) -> bool {
    let (denied_under_sudo, denied) = without_privilege(denied);
    let (under_sudo, words) = without_privilege(words);
    same_program_and_arguments(denied, words) && (under_sudo || !denied_under_sudo)
}

/// Whether `words` names the same program as `denied`, by its basename, with the same
/// arguments after it.
fn same_program_and_arguments(denied: &[String], words: &[String]) -> bool {
    match (denied.split_first(), words.split_first()) {
        (Some((denied_program, denied_rest)), Some((program, rest))) => {
            basename(denied_program) == basename(program) && denied_rest == rest
        }
        (None, None) => true,
        _ => false,
    }
}

/// Whether what runs as another user cannot be told from `words`: `su`, which is a shell,
/// options and variables of `sudo`'s own, as in `sudo -u root <command>`, or one such program
/// run under another.
fn hides_what_it_runs(words: &[String]) -> bool {
    let (privileged, inner) = without_privilege(words);
    privileged
        && (words
            .first()
            .is_some_and(|program| basename(program) == "su")
            || inner.first().is_some_and(|first| {
                first.starts_with('-') || first.contains('=') || is_privileged(first)
            }))
}

/// Why rules do not allow a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleRefusal {
    /// Nothing allows it; there is no more to say.
    NotAllowed,
    Denied,
    DeniedProgram(String),
    Unreadable(ShellRefusal),
    NotPosixShell,
    Operator(ShellOperator),
    Privilege,
    /// What would run as another user cannot be told, to hold it against the denied list.
    HiddenCommand,
    SftpReadOnly,
    SftpPath,
    /// A file operation whose effect cannot be checked against the limits.
    SftpUnsupported,
    /// A shell or command while file transfer is limited, on an account that may be forced
    /// to serve files.
    UnprovenShell,
}

impl RuleRefusal {
    /// What to tell the person who asked, beyond that it is not allowed.
    pub fn reason(&self) -> Option<String> {
        match self {
            Self::NotAllowed => None,
            _ => Some(self.to_string()),
        }
    }
}

impl fmt::Display for RuleRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAllowed => f.write_str("it is not allowed"),
            Self::Denied => f.write_str("it is on the denied list"),
            Self::DeniedProgram(program) => write!(f, "{program} is a denied program"),
            Self::Unreadable(why) => write!(f, "command control cannot read it safely: {why}"),
            Self::NotPosixShell => f.write_str(
                "reading it needs a POSIX shell, which this target is not marked as having",
            ),
            Self::Operator(operator) => {
                write!(f, "the operator {} is not allowed", operator.as_str())
            }
            Self::Privilege => f.write_str(
                "sudo is allowed only as `sudo -n <command>` where the policy turns it on, and \
                 su, doas and pkexec are not",
            ),
            Self::HiddenCommand => f.write_str(
                "what it would run as another user cannot be checked against the denied list; \
                 write it as `sudo -n <command>`",
            ),
            Self::SftpReadOnly => f.write_str("only reading files is allowed"),
            Self::SftpPath => f.write_str("the path is outside what is allowed"),
            Self::SftpUnsupported => {
                f.write_str("this file operation cannot be checked against the limits")
            }
            Self::UnprovenShell => f.write_str(
                "with file transfer off or limited, this needs the target to be marked as \
                 having a POSIX shell",
            ),
        }
    }
}

enum ArgumentPattern {
    Exact(String),
    /// `*`: one value that is not an option.
    One,
    /// `prefix*`
    Prefix(String),
    /// `**`, at the end: anything.
    Rest,
}

/// One line of `patterns`: a program and what its arguments may be.
struct CommandPattern {
    program: String,
    arguments: Vec<ArgumentPattern>,
}

impl CommandPattern {
    fn parse(input: &str) -> Result<Self, String> {
        let mut words = parse_pattern_words(input)
            .map_err(|why| why.to_string())?
            .into_iter();
        let program = words.next().map(|word| word.text).unwrap_or_default();
        if is_privileged(&program) {
            return Err("write the command itself and turn sudo on".into());
        }
        let mut arguments = vec![];
        for word in words {
            if matches!(arguments.last(), Some(ArgumentPattern::Rest)) {
                return Err("\"**\" can only be last".into());
            }
            arguments.push(match word.stars {
                Stars::None => ArgumentPattern::Exact(word.text),
                Stars::One => ArgumentPattern::One,
                Stars::Suffix => ArgumentPattern::Prefix(word.text),
                Stars::Rest => ArgumentPattern::Rest,
            });
        }
        Ok(Self { program, arguments })
    }

    fn matches(&self, words: &[String]) -> bool {
        let Some((program, arguments)) = words.split_first() else {
            return false;
        };
        if *program != self.program {
            return false;
        }
        let mut arguments = arguments.iter();
        for pattern in &self.arguments {
            let fits = match pattern {
                ArgumentPattern::Rest => return true,
                ArgumentPattern::Exact(value) => arguments.next() == Some(value),
                ArgumentPattern::One => arguments.next().is_some_and(|a| !a.starts_with('-')),
                ArgumentPattern::Prefix(prefix) => arguments.next().is_some_and(|a| {
                    a.starts_with(prefix.as_str())
                        && (!a.starts_with('-') || prefix.starts_with('-'))
                        // A path kept under a directory must not climb out of it.
                        && !a.split('/').any(|part| part == "..")
                }),
            };
            if !fits {
                return false;
            }
        }
        arguments.next().is_none()
    }
}

/// The start of the commands a pattern allows, as one would type it, for completing it from:
/// its words up to the first `*`. `None` when that could not be typed.
pub fn pattern_stem(pattern: &str) -> Option<String> {
    let mut typed = vec![];
    let mut prefix = None;
    let mut more = false;
    for word in parse_pattern_words(pattern).ok()? {
        match word.stars {
            Stars::None => typed.push(word.text),
            Stars::Suffix => {
                prefix = Some(word.text);
                break;
            }
            Stars::One | Stars::Rest => {
                more = true;
                break;
            }
        }
    }
    typed.extend(prefix);
    let mut stem = CommandLine {
        commands: vec![typed],
        operators: vec![],
    }
    .render();
    // A word with a quote in it is written with a backslash, which is not taken when typed.
    parse_command_line(&stem).ok()?;
    if more {
        stem.push(' ');
    }
    Some(stem)
}

/// Which way an `scp` run on the target moves files.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScpDirection {
    Download,
    Upload,
}

/// `words` as the `scp` the legacy protocol runs on the target, or `None`.
fn scp_direction(words: &[String]) -> Option<ScpDirection> {
    let (program, mut rest) = words.split_first()?;
    if program != "scp" && program != "/usr/bin/scp" {
        return None;
    }
    let mut direction = None;
    while let Some((flag, after)) = rest.split_first() {
        if flag == "--" {
            rest = after;
            return direction.filter(|_| !rest.is_empty());
        }
        let Some(letters) = flag.strip_prefix('-') else {
            break;
        };
        if letters.is_empty() {
            return None;
        }
        for letter in letters.chars() {
            let way = match letter {
                'f' => ScpDirection::Download,
                't' => ScpDirection::Upload,
                'v' | 'r' | 'p' | 'd' | 'q' => continue,
                _ => return None,
            };
            if direction.replace(way).is_some() {
                return None;
            }
        }
        rest = after;
    }
    // Without `--`, nothing after the flags may look like one.
    direction.filter(|_| !rest.is_empty() && rest.iter().all(|path| !path.starts_with('-')))
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Commands run on their own, without an interactive shell.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Object)]
#[serde(default, deny_unknown_fields)]
#[oai(rename = "SshExecControl", deny_unknown_fields)]
pub struct SshExecControl {
    #[oai(default)]
    pub mode: SshExecMode,
    /// The commands allowed when `mode` is `list`, each compared exactly.
    #[oai(default)]
    pub commands: Vec<String>,
    /// Commands refused even if the rest of the rules would allow them. On a target marked
    /// as having a POSIX shell the same words written differently are refused too, also in a
    /// pipe or a sequence and under sudo. With `mode` `any` this is only a guardrail: a
    /// command written so that it cannot be read (with variables, globs or redirections), or
    /// run by another program such as `sh -c`, is matched only byte for byte.
    #[oai(default)]
    pub denied: Vec<String>,
    // The fields below are left out of stored rules while unused, so that a server from
    // before them can still read those rules.
    /// With `mode` `list`, commands allowed by their words: a program, then its arguments,
    /// where `*` is one value that is not an option, `prefix*` a value starting so and
    /// without `..`, and `**` at the end anything.
    #[oai(default)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub patterns: Vec<String>,
    /// Programs that may not be run, by name, whatever path they are given by. A guardrail:
    /// a program that runs others gets round it.
    #[oai(default)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub denied_programs: Vec<String>,
    /// With `mode` `list`: allowed commands may be joined with `|`.
    #[oai(default)]
    #[serde(skip_serializing_if = "is_false")]
    pub pipes: bool,
    /// With `mode` `list`: allowed commands may be joined with `;`, `&&` and `||`.
    #[oai(default)]
    #[serde(skip_serializing_if = "is_false")]
    pub sequences: bool,
    /// Allowed commands may be run as `sudo -n <command>`.
    #[oai(default)]
    #[serde(skip_serializing_if = "is_false")]
    pub sudo: bool,
    /// Copying from the target with the legacy scp protocol.
    #[oai(default)]
    #[serde(skip_serializing_if = "is_false")]
    pub scp_download: bool,
    /// Copying to the target with the legacy scp protocol.
    #[oai(default)]
    #[serde(skip_serializing_if = "is_false")]
    pub scp_upload: bool,
}

impl SshExecControl {
    /// Whether `command` may be run. `Ok(Some(..))` is what to send the target in its place:
    /// the command as it was read.
    pub fn decide(&self, command: &str, posix_shell: bool) -> Result<Option<String>, RuleRefusal> {
        let listed = |list: &[String]| list.iter().any(|entry| entry == command);
        if listed(&self.denied) {
            return Err(RuleRefusal::Denied);
        }
        let exact = match self.mode {
            SshExecMode::Any => true,
            SshExecMode::None => false,
            SshExecMode::List => listed(&self.commands),
        };
        // Allowed as written, with nothing that needs it to be read.
        if exact && self.denied_programs.is_empty() {
            // Still refused if it can be told to be a denied command written differently.
            // What cannot be read passes: with any command allowed the list is a guardrail.
            if posix_shell
                && !self.denied.is_empty()
                && let Ok(line) = parse_command_line(command)
            {
                if self.denies(&line) {
                    return Err(RuleRefusal::Denied);
                }
                // A command listed word for word was approved as it is.
                if self.mode == SshExecMode::Any
                    && line.commands.iter().any(|words| hides_what_it_runs(words))
                {
                    return Err(RuleRefusal::HiddenCommand);
                }
            }
            return Ok(None);
        }
        if !exact && !self.reads_commands() {
            return Err(RuleRefusal::NotAllowed);
        }
        if !posix_shell {
            return Err(RuleRefusal::NotPosixShell);
        }
        let line = parse_command_line(command).map_err(RuleRefusal::Unreadable)?;
        // What is forwarded is the line as read, so that is what must not be denied.
        if self.denies(&line) {
            return Err(RuleRefusal::Denied);
        }
        self.check_line(&line, exact)?;
        Ok(Some(line.render()))
    }

    /// Whether the line, as read, is a denied one or runs a denied command.
    fn denies(&self, line: &CommandLine) -> bool {
        self.denied.iter().any(|entry| {
            parse_command_line(entry).is_ok_and(|entry| {
                entry == *line
                    || matches!(entry.commands.as_slice(), [denied]
                        if line.commands.iter().any(|words| same_command(denied, words)))
            })
        })
    }

    /// Whether something not listed word for word can still be allowed.
    fn reads_commands(&self) -> bool {
        let by_words = self.mode == SshExecMode::List
            && (!self.patterns.is_empty() || self.pipes || self.sequences || self.sudo);
        by_words || self.scp_download || self.scp_upload
    }

    /// `listed`: the whole line is allowed as it stands, leaving only what is denied.
    fn check_line(&self, line: &CommandLine, listed: bool) -> Result<(), RuleRefusal> {
        if let [words] = line.commands.as_slice()
            && !listed
            && self.allows_scp(words)
        {
            return self.check_denied(words);
        }
        if !listed {
            if self.mode != SshExecMode::List {
                return Err(RuleRefusal::NotAllowed);
            }
            for &operator in &line.operators {
                let allowed = if operator == ShellOperator::Pipe {
                    self.pipes
                } else {
                    self.sequences
                };
                if !allowed {
                    return Err(RuleRefusal::Operator(operator));
                }
            }
        }
        for words in &line.commands {
            self.check_command(words, listed)?;
        }
        Ok(())
    }

    fn allows_scp(&self, words: &[String]) -> bool {
        match scp_direction(words) {
            Some(ScpDirection::Download) => self.scp_download,
            Some(ScpDirection::Upload) => self.scp_upload,
            None => false,
        }
    }

    fn check_command(&self, words: &[String], listed: bool) -> Result<(), RuleRefusal> {
        let words = match words.first() {
            Some(program) if is_privileged(program) => self.under_sudo(words)?,
            _ => words,
        };
        self.check_denied(words)?;
        if listed || self.permits(words) {
            Ok(())
        } else {
            Err(RuleRefusal::NotAllowed)
        }
    }

    fn check_denied(&self, words: &[String]) -> Result<(), RuleRefusal> {
        let program = words.first().map(|program| basename(program));
        match program {
            Some(program) if self.denied_programs.iter().any(|denied| denied == program) => {
                Err(RuleRefusal::DeniedProgram(program.to_owned()))
            }
            _ => Ok(()),
        }
    }

    /// The command `sudo -n` is asked to run. Nothing else sudo can do is understood, and
    /// the program has to be sudo itself, not something of the same name elsewhere.
    fn under_sudo<'a>(&self, words: &'a [String]) -> Result<&'a [String], RuleRefusal> {
        let [program, flag, rest @ ..] = words else {
            return Err(RuleRefusal::Privilege);
        };
        if !self.sudo || (program != "sudo" && program != "/usr/bin/sudo") || flag != "-n" {
            return Err(RuleRefusal::Privilege);
        }
        let inner = match rest {
            [dashes, inner @ ..] if dashes == "--" => inner,
            _ => rest,
        };
        match inner.first() {
            // sudo takes `-x` as its own option and `A=b` as a variable to set.
            Some(program)
                if !program.starts_with('-')
                    && !program.contains('=')
                    && !is_privileged(program) =>
            {
                Ok(inner)
            }
            _ => Err(RuleRefusal::Privilege),
        }
    }

    /// Whether one command is listed, by its words or by a pattern.
    fn permits(&self, words: &[String]) -> bool {
        self.commands.iter().any(|entry| {
            parse_command_line(entry)
                .is_ok_and(|line| matches!(line.commands.as_slice(), [only] if only == words))
        }) || self.patterns.iter().any(|pattern| {
            CommandPattern::parse(pattern).is_ok_and(|pattern| pattern.matches(words))
        })
    }
}

/// Tunnels through the SSH connection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Object)]
#[serde(default, deny_unknown_fields)]
#[oai(rename = "SshForwardingControl", deny_unknown_fields)]
pub struct SshForwardingControl {
    /// To addresses reached from the target (`ssh -L`, `-D`, `-W`, `-J`).
    #[oai(default)]
    pub local: bool,
    /// Listening on the target (`ssh -R`).
    #[oai(default)]
    pub remote: bool,
    /// To and from Unix sockets on the target.
    #[oai(default)]
    pub socket: bool,
    /// The SSH agent (`ssh -A`).
    #[oai(default)]
    pub agent: bool,
    /// X11 (`ssh -X`).
    #[oai(default)]
    pub x11: bool,
}

/// What an SSH connection may do. Everything left out is refused.
// `exec` and `forwarding` have no `oai(default)`: the API asks for them outright, which also
// keeps generated clients to one type for each. Stored rules may still leave them out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Object)]
#[serde(default, deny_unknown_fields)]
#[oai(rename = "SshControlRules", deny_unknown_fields)]
pub struct SshControlRules {
    /// The rule format: 1.
    #[oai(default = "current_rules_version")]
    pub version: u32,
    /// An interactive shell.
    #[oai(default)]
    pub shell: bool,
    /// A restricted shell for people without a full one: Warpgate shows the prompt, and each
    /// line is checked and run on its own, like a command sent without a shell. The target's
    /// shell never sees what is typed.
    #[oai(default)]
    #[serde(skip_serializing_if = "is_false")]
    pub console: bool,
    /// With `console`: where `cd` may move to, as absolute paths, each with everything under
    /// it; `/` is anywhere. Empty keeps every command in the home directory. Where `cd` leads is
    /// judged after links are followed, so write these without links. Needs the target to be
    /// marked as having a POSIX shell.
    #[oai(default)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub console_directories: Vec<String>,
    pub exec: SshExecControl,
    /// File transfer over the SFTP subsystem. Other subsystems are always refused. Unless it
    /// is allowed without limits, a shell or command also needs the target to be marked as
    /// having a POSIX shell.
    #[oai(default)]
    pub sftp: bool,
    /// SFTP may only read: nothing is uploaded, changed, moved or removed.
    #[oai(default)]
    #[serde(skip_serializing_if = "is_false")]
    pub sftp_read_only: bool,
    /// The only directories and files SFTP may touch, as absolute paths; anywhere if empty.
    /// Links are followed on the target first, so a path is judged by where it leads: write
    /// these as the target resolves them, without links.
    #[oai(default)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sftp_paths: Vec<String>,
    /// Directories and files SFTP may not touch, also inside the allowed ones. Compared with
    /// the case as written. Where one is reached through a link, what it leads to is denied
    /// too.
    #[oai(default)]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sftp_denied_paths: Vec<String>,
    pub forwarding: SshForwardingControl,
    /// Environment variables the client may set: a name, or the start of one followed by `*`.
    #[oai(default)]
    pub env: Vec<String>,
}

const fn current_rules_version() -> u32 {
    CONTROL_RULES_VERSION
}

impl Default for SshControlRules {
    fn default() -> Self {
        Self {
            version: CONTROL_RULES_VERSION,
            shell: false,
            console: false,
            console_directories: Vec::new(),
            exec: SshExecControl::default(),
            sftp: false,
            sftp_read_only: false,
            sftp_paths: Vec::new(),
            sftp_denied_paths: Vec::new(),
            forwarding: SshForwardingControl::default(),
            env: Vec::new(),
        }
    }
}

/// What a file operation does to a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SftpAccess {
    Read,
    Write,
    /// Moving or removing the entry, which takes along everything under it.
    Replace,
    /// Anything that cannot be checked, such as making a symbolic link.
    Other,
}

/// The names along a path: a doubled or trailing slash adds none.
fn components(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    path.split(|&b| b == b'/').filter(|part| !part.is_empty())
}

/// Whether `path` is `directory` or somewhere under it.
fn within(path: &[u8], directory: &[u8]) -> bool {
    let mut parts = components(path);
    path.starts_with(b"/") == directory.starts_with(b"/")
        && components(directory).all(|part| parts.next() == Some(part))
}

/// The kinds of request a control policy decides on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[oai(rename = "SshRequestKind")]
pub enum SshRequestKind {
    #[oai(rename = "shell")]
    Shell,
    #[oai(rename = "exec")]
    Exec,
    #[oai(rename = "subsystem")]
    Subsystem,
    #[oai(rename = "env")]
    Env,
    #[oai(rename = "local_forward")]
    LocalForward,
    #[oai(rename = "local_socket_forward")]
    LocalSocketForward,
    #[oai(rename = "remote_forward")]
    RemoteForward,
    #[oai(rename = "remote_socket_forward")]
    RemoteSocketForward,
    #[oai(rename = "x11")]
    X11,
    #[oai(rename = "agent_forward")]
    AgentForward,
    /// Reading a file or directory over SFTP, by the path links lead to.
    #[oai(rename = "sftp_read")]
    SftpRead,
    /// Changing one.
    #[oai(rename = "sftp_write")]
    SftpWrite,
}

impl SshRequestKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Exec => "exec",
            Self::Subsystem => "subsystem",
            Self::Env => "env",
            Self::LocalForward => "local_forward",
            Self::LocalSocketForward => "local_socket_forward",
            Self::RemoteForward => "remote_forward",
            Self::RemoteSocketForward => "remote_socket_forward",
            Self::X11 => "x11",
            Self::AgentForward => "agent_forward",
            Self::SftpRead => "sftp_read",
            Self::SftpWrite => "sftp_write",
        }
    }
}

/// One thing an SSH connection asks to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshRequest<'a> {
    Shell,
    Exec(&'a str),
    Subsystem(&'a str),
    /// Setting an environment variable, by name.
    Env(&'a str),
    /// A connection the target opens somewhere else.
    LocalForward {
        host: &'a str,
        port: u32,
    },
    LocalSocketForward(&'a str),
    /// The target listening, and sending what arrives back to the client.
    RemoteForward {
        address: &'a str,
        port: u32,
    },
    RemoteSocketForward(&'a str),
    X11,
    AgentForward,
    SftpRead(&'a str),
    SftpWrite(&'a str),
}

impl<'a> SshRequest<'a> {
    /// A request described as data, for trying rules out. `value` is the command, the name or
    /// the destination; the kinds that have one of their own need it.
    pub fn from_parts(kind: SshRequestKind, value: Option<&'a str>) -> Result<Self, &'static str> {
        let value = value.filter(|value| !value.is_empty());
        let required = || value.ok_or("Give the value to check.");
        let destination = value.unwrap_or_default();
        Ok(match kind {
            SshRequestKind::Shell => Self::Shell,
            SshRequestKind::Exec => Self::Exec(required()?),
            SshRequestKind::Subsystem => Self::Subsystem(required()?),
            SshRequestKind::Env => Self::Env(required()?),
            SshRequestKind::LocalForward => Self::LocalForward {
                host: destination,
                port: 0,
            },
            SshRequestKind::LocalSocketForward => Self::LocalSocketForward(destination),
            SshRequestKind::RemoteForward => Self::RemoteForward {
                address: destination,
                port: 0,
            },
            SshRequestKind::RemoteSocketForward => Self::RemoteSocketForward(destination),
            SshRequestKind::X11 => Self::X11,
            SshRequestKind::AgentForward => Self::AgentForward,
            SshRequestKind::SftpRead => Self::SftpRead(required()?),
            SshRequestKind::SftpWrite => Self::SftpWrite(required()?),
        })
    }

    pub const fn kind(&self) -> SshRequestKind {
        match self {
            Self::Shell => SshRequestKind::Shell,
            Self::Exec(_) => SshRequestKind::Exec,
            Self::Subsystem(_) => SshRequestKind::Subsystem,
            Self::Env(_) => SshRequestKind::Env,
            Self::LocalForward { .. } => SshRequestKind::LocalForward,
            Self::LocalSocketForward(_) => SshRequestKind::LocalSocketForward,
            Self::RemoteForward { .. } => SshRequestKind::RemoteForward,
            Self::RemoteSocketForward(_) => SshRequestKind::RemoteSocketForward,
            Self::X11 => SshRequestKind::X11,
            Self::AgentForward => SshRequestKind::AgentForward,
            Self::SftpRead(_) => SshRequestKind::SftpRead,
            Self::SftpWrite(_) => SshRequestKind::SftpWrite,
        }
    }

    /// What may be written down about a request: a name or a destination. Never a command
    /// line, which can carry passwords and tokens.
    pub fn recordable_detail(&self) -> Option<String> {
        match *self {
            Self::Shell | Self::Exec(_) | Self::X11 | Self::AgentForward => None,
            Self::Subsystem(name) | Self::Env(name) => Some(name.to_owned()),
            Self::LocalForward { host, port } => Some(format!("{host}:{port}")),
            Self::RemoteForward { address, port } => Some(format!("{address}:{port}")),
            Self::LocalSocketForward(path)
            | Self::RemoteSocketForward(path)
            | Self::SftpRead(path)
            | Self::SftpWrite(path) => Some(path.to_owned()),
        }
    }

    /// The request in words, to tell the person who made it.
    pub fn describe(&self) -> String {
        match *self {
            Self::Shell => "an interactive shell".to_owned(),
            Self::Exec(_) => "this command".to_owned(),
            Self::Subsystem("sftp") => "file transfer (SFTP)".to_owned(),
            Self::Subsystem(name) => format!("the \"{name}\" subsystem"),
            Self::Env(name) => format!("setting the environment variable {name}"),
            Self::LocalForward { .. } => "port forwarding".to_owned(),
            Self::LocalSocketForward(_) | Self::RemoteSocketForward(_) => {
                "Unix socket forwarding".to_owned()
            }
            Self::RemoteForward { .. } => "remote port forwarding".to_owned(),
            Self::X11 => "X11 forwarding".to_owned(),
            Self::AgentForward => "SSH agent forwarding".to_owned(),
            Self::SftpRead(_) => "reading this path over SFTP".to_owned(),
            Self::SftpWrite(_) => "changing this path over SFTP".to_owned(),
        }
    }
}

fn env_name_matches(pattern: &str, name: &str) -> bool {
    pattern
        .strip_suffix('*')
        .map_or_else(|| pattern == name, |start| name.starts_with(start))
}

impl SshControlRules {
    /// Whether the rules allow `request` on a target whose shell is, or is not, known to be a
    /// POSIX one. `Ok(Some(..))` is a command to run in place of the one asked for.
    pub fn decide(
        &self,
        request: &SshRequest<'_>,
        posix_shell: bool,
    ) -> Result<Option<String>, RuleRefusal> {
        let allowed = match *request {
            SshRequest::Exec(command) => {
                let forward = self.exec.decide(command, posix_shell)?;
                self.proven_shell(posix_shell)?;
                return Ok(forward);
            }
            SshRequest::Shell => {
                if self.shell {
                    self.proven_shell(posix_shell)?;
                }
                self.shell
            }
            SshRequest::Subsystem(name) => name == "sftp" && self.sftp,
            SshRequest::Env(name) => self
                .env
                .iter()
                .any(|pattern| env_name_matches(pattern, name)),
            SshRequest::LocalForward { .. } => self.forwarding.local,
            SshRequest::RemoteForward { .. } => self.forwarding.remote,
            SshRequest::LocalSocketForward(_) | SshRequest::RemoteSocketForward(_) => {
                self.forwarding.socket
            }
            SshRequest::X11 => self.forwarding.x11,
            SshRequest::AgentForward => self.forwarding.agent,
            SshRequest::SftpRead(path) | SshRequest::SftpWrite(path) => {
                if !self.sftp {
                    return Err(RuleRefusal::NotAllowed);
                }
                let access = if matches!(request, SshRequest::SftpRead(_)) {
                    SftpAccess::Read
                } else {
                    SftpAccess::Write
                };
                return self
                    .decide_file(access, Some(path.as_bytes()))
                    .map(|()| None);
            }
        };
        if allowed {
            Ok(None)
        } else {
            Err(RuleRefusal::NotAllowed)
        }
    }

    /// Unless file transfer is unrestricted, a shell or command needs an account known to run
    /// a shell: one forced to serve files would take SFTP on either, unfiltered.
    fn proven_shell(&self, posix_shell: bool) -> Result<(), RuleRefusal> {
        let files_free = self.sftp && !self.limits_sftp();
        if files_free || posix_shell {
            Ok(())
        } else {
            Err(RuleRefusal::UnprovenShell)
        }
    }

    /// Whether file transfer is allowed but held to something.
    pub fn limits_sftp(&self) -> bool {
        self.sftp
            && (self.sftp_read_only
                || !self.sftp_paths.is_empty()
                || !self.sftp_denied_paths.is_empty())
    }

    /// Whether the SFTP limits allow `access` to `path`, which is absolute and has no links
    /// left in it. Without a path only what is done is judged.
    pub fn decide_file(&self, access: SftpAccess, path: Option<&[u8]>) -> Result<(), RuleRefusal> {
        match access {
            SftpAccess::Other if self.limits_sftp() => return Err(RuleRefusal::SftpUnsupported),
            SftpAccess::Write | SftpAccess::Replace if self.sftp_read_only => {
                return Err(RuleRefusal::SftpReadOnly);
            }
            _ => {}
        }
        let Some(path) = path else {
            return Ok(());
        };
        let denied = self.sftp_denied_paths.iter().any(|denied| {
            within(path, denied.as_bytes())
                // Moving a directory above a denied one would take it somewhere allowed.
                || (access == SftpAccess::Replace && within(denied.as_bytes(), path))
        });
        let allowed = self.sftp_paths.is_empty()
            || self
                .sftp_paths
                .iter()
                .any(|allowed| within(path, allowed.as_bytes()));
        if denied || !allowed {
            Err(RuleRefusal::SftpPath)
        } else {
            Ok(())
        }
    }

    fn validate_paths(&self) -> Result<(), String> {
        let limited = self.sftp_read_only
            || !self.sftp_paths.is_empty()
            || !self.sftp_denied_paths.is_empty();
        if limited && !self.sftp {
            return Err("SFTP limits need SFTP to be allowed.".into());
        }
        if !self.console_directories.is_empty() && !self.console {
            return Err("Directories for cd need the restricted shell to be on.".into());
        }
        for paths in [
            &self.sftp_paths,
            &self.sftp_denied_paths,
            &self.console_directories,
        ] {
            if paths.len() > MAX_CONTROL_PATHS {
                return Err(format!("A list holds up to {MAX_CONTROL_PATHS} paths."));
            }
            for path in paths {
                let malformed = !path.starts_with('/')
                    || path.len() > MAX_CONTROL_COMMAND_LENGTH
                    || path.chars().any(char::is_control)
                    || path.contains("//")
                    || path.split('/').any(|part| part == "." || part == "..");
                if malformed {
                    return Err(
                        "A path starts with \"/\" and is written out in full, without \"//\", \
                         \".\" or \"..\"."
                            .into(),
                    );
                }
            }
        }
        Ok(())
    }

    /// Whether the restricted shell may move into `directory`, which is absolute and has no
    /// links left in it.
    pub fn allows_console_directory(&self, directory: &str) -> bool {
        self.console_directories
            .iter()
            .any(|allowed| within(directory.as_bytes(), allowed.as_bytes()))
    }

    /// Rules as they were stored. `None` if they cannot be read in full.
    pub fn from_stored(value: serde_json::Value) -> Option<Self> {
        serde_json::from_value::<Self>(value)
            .ok()
            .filter(|rules| rules.version == CONTROL_RULES_VERSION)
    }

    /// Whether the rules can be saved; the error says what to change.
    pub fn validate(&self) -> Result<(), String> {
        if self.version != CONTROL_RULES_VERSION {
            return Err(format!(
                "Rules version {} is not supported. Use version {CONTROL_RULES_VERSION}.",
                self.version
            ));
        }
        match self.exec.mode {
            SshExecMode::List if self.exec.commands.is_empty() && self.exec.patterns.is_empty() => {
                return Err(
                    "List at least one command or pattern, or set the command mode to \"none\"."
                        .into(),
                );
            }
            SshExecMode::Any | SshExecMode::None if !self.exec.commands.is_empty() => {
                return Err("A list of allowed commands needs the command mode \"list\".".into());
            }
            SshExecMode::None
                if !self.exec.denied.is_empty() || !self.exec.denied_programs.is_empty() =>
            {
                return Err(
                    "No command is allowed in the command mode \"none\". Remove what is denied."
                        .into(),
                );
            }
            _ => {}
        }
        if self.exec.mode != SshExecMode::List
            && (!self.exec.patterns.is_empty() || self.exec.pipes || self.exec.sequences)
        {
            return Err("Patterns, pipes and sequences need the command mode \"list\".".into());
        }
        if self.exec.mode == SshExecMode::None && self.exec.sudo {
            return Err("sudo needs commands to run: change the command mode.".into());
        }
        if self.console && self.shell {
            return Err(
                "A restricted shell is for people without a full one: turn one of the two off."
                    .into(),
            );
        }
        if self.console && self.exec.mode == SshExecMode::None {
            return Err("A restricted shell runs commands, so commands have to be allowed.".into());
        }
        self.validate_patterns()?;
        self.validate_paths()?;
        // A denied command is held against the words of what is read, so where commands are
        // read it has to be readable itself, or it would silently match nothing.
        if (self.exec.reads_commands() || !self.exec.denied_programs.is_empty())
            && let Some(entry) = self
                .exec
                .denied
                .iter()
                .find(|entry| parse_command_line(entry).is_err())
        {
            return Err(format!(
                "The denied command \"{entry}\" cannot be read, so it could not be matched. Put \
                 quotes around its special characters."
            ));
        }
        for commands in [&self.exec.commands, &self.exec.denied] {
            if commands.len() > MAX_CONTROL_COMMANDS {
                return Err(format!(
                    "A list holds up to {MAX_CONTROL_COMMANDS} commands."
                ));
            }
            for command in commands {
                if command.is_empty() || command.trim() != command.as_str() {
                    return Err(
                        "A command cannot be empty, or start or end with a space or a line \
                         break."
                            .into(),
                    );
                }
                if command.len() > MAX_CONTROL_COMMAND_LENGTH {
                    return Err(format!(
                        "A command is up to {MAX_CONTROL_COMMAND_LENGTH} bytes long."
                    ));
                }
            }
        }
        if self.env.len() > MAX_CONTROL_ENV_NAMES {
            return Err(format!(
                "A policy lists up to {MAX_CONTROL_ENV_NAMES} environment variables."
            ));
        }
        for pattern in &self.env {
            let start = pattern.strip_suffix('*').unwrap_or(pattern);
            let malformed = pattern.is_empty()
                || pattern.len() > MAX_CONTROL_ENV_NAME_LENGTH
                || start
                    .chars()
                    .any(|c| c == '*' || c == '=' || c.is_whitespace() || c.is_control());
            if malformed {
                return Err(
                    "An environment variable is a name, or the start of one followed by \"*\", \
                     with no spaces or \"=\"."
                        .into(),
                );
            }
        }
        Ok(())
    }

    fn validate_patterns(&self) -> Result<(), String> {
        if self.exec.patterns.len() > MAX_CONTROL_COMMANDS
            || self.exec.denied_programs.len() > MAX_CONTROL_COMMANDS
        {
            return Err(format!(
                "A list holds up to {MAX_CONTROL_COMMANDS} entries."
            ));
        }
        for pattern in &self.exec.patterns {
            if pattern.len() > MAX_CONTROL_COMMAND_LENGTH {
                return Err(format!(
                    "A pattern is up to {MAX_CONTROL_COMMAND_LENGTH} bytes long."
                ));
            }
            if let Err(why) = CommandPattern::parse(pattern) {
                return Err(format!("\"{pattern}\" cannot be used as a pattern: {why}."));
            }
        }
        for program in &self.exec.denied_programs {
            let malformed = program.is_empty()
                || program.len() > MAX_CONTROL_ENV_NAME_LENGTH
                || program
                    .chars()
                    .any(|c| "/*=".contains(c) || c.is_whitespace() || c.is_control());
            if malformed {
                return Err(
                    "A denied program is a name on its own, without a path, spaces or \"*\"."
                        .into(),
                );
            }
        }
        Ok(())
    }

    /// The rules in words, without any command text.
    pub fn describe(&self) -> String {
        let allowed = |value: bool| if value { "allowed" } else { "refused" };
        let exec = &self.exec;
        let mut commands = vec![match exec.mode {
            SshExecMode::None => "none".to_owned(),
            SshExecMode::Any => "any".to_owned(),
            SshExecMode::List => format!("{} listed", exec.commands.len()),
        }];
        for (count, what) in [
            (exec.patterns.len(), "patterns"),
            (exec.denied.len(), "denied"),
            (exec.denied_programs.len(), "programs denied"),
        ] {
            if count > 0 {
                commands.push(format!("{count} {what}"));
            }
        }
        for (on, what) in [
            (exec.pipes, "pipes"),
            (exec.sequences, "sequences"),
            (exec.sudo, "sudo -n"),
            (exec.scp_download, "scp download"),
            (exec.scp_upload, "scp upload"),
        ] {
            if on {
                commands.push(what.to_owned());
            }
        }
        let commands = commands.join(", ");
        let forwarding = [
            ("local", self.forwarding.local),
            ("remote", self.forwarding.remote),
            ("socket", self.forwarding.socket),
            ("agent", self.forwarding.agent),
            ("X11", self.forwarding.x11),
        ]
        .into_iter()
        .filter_map(|(name, on)| on.then_some(name))
        .collect::<Vec<_>>();
        let forwarding = if forwarding.is_empty() {
            "none".to_owned()
        } else {
            forwarding.join(", ")
        };
        let mut sftp = allowed(self.sftp).to_owned();
        if self.sftp_read_only {
            sftp.push_str(", read-only");
        }
        for (count, what) in [
            (self.sftp_paths.len(), "paths allowed"),
            (self.sftp_denied_paths.len(), "paths denied"),
        ] {
            if count > 0 {
                sftp.push_str(&format!(", {count} {what}"));
            }
        }
        let shell = match (self.console, self.console_directories.len()) {
            (false, _) => allowed(self.shell).to_owned(),
            (true, 0) => "refused, restricted shell instead".to_owned(),
            (true, count) => {
                format!("refused, restricted shell instead (cd into {count} directories)")
            }
        };
        format!(
            "shell {shell}; commands: {commands}; SFTP {sftp}; forwarding: {forwarding}; \
             environment variables: {}",
            self.env.len()
        )
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    impl SshControlRules {
        /// Allowed on a target not marked as having a POSIX shell.
        fn allows(&self, request: &SshRequest<'_>) -> bool {
            self.decide(request, false).is_ok()
        }
    }

    fn owned(list: &[&str]) -> Vec<String> {
        list.iter().map(|&c| c.to_owned()).collect()
    }

    fn listed(commands: &[&str], denied: &[&str]) -> SshControlRules {
        SshControlRules {
            exec: SshExecControl {
                mode: SshExecMode::List,
                commands: owned(commands),
                denied: owned(denied),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn patterns(patterns: &[&str]) -> SshExecControl {
        SshExecControl {
            mode: SshExecMode::List,
            patterns: owned(patterns),
            ..Default::default()
        }
    }

    fn any_but(programs: &[&str]) -> SshExecControl {
        SshExecControl {
            mode: SshExecMode::Any,
            denied_programs: owned(programs),
            ..Default::default()
        }
    }

    fn runs(exec: &SshExecControl, command: &str) -> bool {
        exec.decide(command, true).is_ok()
    }

    const EVERY_REQUEST: [SshRequest<'static>; 12] = [
        SshRequest::Shell,
        SshRequest::Exec("id"),
        SshRequest::Subsystem("sftp"),
        SshRequest::Env("LANG"),
        SshRequest::LocalForward {
            host: "db",
            port: 5432,
        },
        SshRequest::LocalSocketForward("/run/a.sock"),
        SshRequest::RemoteForward {
            address: "localhost",
            port: 8080,
        },
        SshRequest::RemoteSocketForward("/run/b.sock"),
        SshRequest::X11,
        SshRequest::AgentForward,
        SshRequest::SftpRead("/etc/hosts"),
        SshRequest::SftpWrite("/etc/hosts"),
    ];

    #[test]
    fn empty_rules_allow_nothing() {
        let rules = SshControlRules::from_stored(json!({})).expect("readable");
        for request in EVERY_REQUEST {
            assert!(!rules.allows(&request), "{request:?}");
        }
    }

    #[test]
    fn commands_are_compared_exactly() {
        let mut rules = listed(&["systemctl status nginx"], &[]);
        rules.sftp = true;
        assert!(rules.allows(&SshRequest::Exec("systemctl status nginx")));
        for other in [
            "systemctl status nginx ",
            " systemctl status nginx",
            "systemctl  status nginx",
            "systemctl status nginx; id",
            "systemctl status nginx && id",
            "SYSTEMCTL status nginx",
            "systemctl status",
            "",
        ] {
            assert!(!rules.allows(&SshRequest::Exec(other)), "{other:?}");
        }
    }

    #[test]
    fn a_denied_command_wins_over_the_rest() {
        assert!(!listed(&["id"], &["id"]).allows(&SshRequest::Exec("id")));
        let any = SshControlRules {
            exec: SshExecControl {
                mode: SshExecMode::Any,
                denied: vec!["reboot".into()],
                ..Default::default()
            },
            sftp: true,
            ..Default::default()
        };
        assert!(!any.allows(&SshRequest::Exec("reboot")));
        assert!(any.allows(&SshRequest::Exec("uptime")));
    }

    #[test]
    fn a_denied_command_is_refused_however_it_is_written() {
        let exec = SshExecControl {
            mode: SshExecMode::Any,
            denied: owned(&["reboot", "systemctl stop nginx", "sudo -n halt"]),
            ..Default::default()
        };
        for command in [
            "reboot ",
            " reboot",
            "'reboot'",
            "re'bo'ot",
            "ls; reboot",
            "ls | reboot",
            "ls && sudo -n reboot",
            "sudo reboot",
            "systemctl   stop \"nginx\"",
            "sudo -n -- halt",
            "sudo halt",
            "doas reboot",
            "/bin/sudo -n reboot",
            // The same program by another path is still the denied one.
            "/sbin/reboot",
            "/usr/sbin/reboot",
            "/usr/bin/systemctl stop nginx",
            "sudo -n /usr/bin/halt",
        ] {
            assert_eq!(
                exec.decide(command, true),
                Err(RuleRefusal::Denied),
                "{command}"
            );
        }
        for command in [
            "sudo -u root reboot",
            "sudo -E reboot",
            "sudo X=1 reboot",
            "su -c reboot",
            "su root",
            "sudo sudo reboot",
            "sudo -n doas reboot",
            "sudo su -c reboot",
        ] {
            assert_eq!(
                exec.decide(command, true),
                Err(RuleRefusal::HiddenCommand),
                "{command}"
            );
        }
        // Other commands are not the denied ones.
        for command in [
            "reboot now",
            "systemctl stop sshd",
            "halt",
            "echo reboot",
            "sudo apt update",
        ] {
            assert!(runs(&exec, command), "{command}");
        }
        // Where commands cannot be read, only the exact bytes are matched.
        assert_eq!(exec.decide("'reboot'", false), Ok(None));
        assert_eq!(exec.decide("reboot $X", true), Ok(None));

        // The same when the command is read and forwarded in its canonical form.
        let mut listed = patterns(&["reboot", "systemctl * nginx"]);
        listed.denied = owned(&["reboot", "systemctl stop nginx"]);
        assert!(runs(&listed, "systemctl status nginx"));
        for command in [
            "'reboot'",
            "systemctl  stop nginx",
            "systemctl stop 'nginx'",
        ] {
            assert_eq!(
                listed.decide(command, true),
                Err(RuleRefusal::Denied),
                "{command}"
            );
        }
    }

    #[test]
    fn patterns_allow_by_words_and_forward_what_was_read() {
        let exec = patterns(&[
            "systemctl status *",
            "journalctl -u nginx -n **",
            "cat /var/log/*",
        ]);
        for (command, forwarded) in [
            ("systemctl status nginx", "systemctl status nginx"),
            ("systemctl   status 'nginx'", "systemctl status nginx"),
            (
                "journalctl -u nginx -n 100 -f",
                "journalctl -u nginx -n 100 -f",
            ),
            ("journalctl -u nginx -n", "journalctl -u nginx -n"),
            ("cat '/var/log/a b'", "cat '/var/log/a b'"),
        ] {
            assert_eq!(
                exec.decide(command, true),
                Ok(Some(forwarded.to_owned())),
                "{command}"
            );
        }
        for command in [
            "systemctl status",
            "systemctl status a b",
            "systemctl status --host=evil",
            "systemctl stop nginx",
            "/tmp/systemctl status nginx",
            "cat /var/log/../../etc/shadow",
            "cat /etc/shadow",
            "cat /var/log/a /etc/shadow",
            "systemctl status nginx; id",
            "systemctl status nginx | sh",
            "systemctl status $(id)",
            "systemctl status nginx > /etc/passwd",
            "systemctl status nginx\nid",
        ] {
            assert!(!runs(&exec, command), "{command}");
        }
        assert_eq!(
            exec.decide("systemctl status nginx", false),
            Err(RuleRefusal::NotPosixShell)
        );
    }

    #[test]
    fn pipes_and_sequences_check_every_command() {
        let mut exec = patterns(&["journalctl **", "grep *"]);
        exec.commands = owned(&["uptime"]);
        assert!(!runs(&exec, "journalctl -u a | grep error"));
        exec.pipes = true;
        assert!(runs(&exec, "journalctl -u a | grep error"));
        assert!(runs(&exec, "uptime | grep load"));
        assert!(!runs(&exec, "journalctl | sh"));
        assert!(!runs(&exec, "journalctl; uptime"));
        assert!(!runs(&exec, "journalctl && uptime"));
        exec.sequences = true;
        assert!(runs(&exec, "journalctl; uptime && grep x || uptime"));
        assert!(!runs(&exec, "uptime; reboot"));
    }

    #[test]
    fn denied_programs_are_found_wherever_they_are_run() {
        let exec = any_but(&["rm"]);
        assert_eq!(
            exec.decide("ls  -l | wc", true),
            Ok(Some("ls -l | wc".to_owned()))
        );
        for command in [
            "rm x",
            "/bin/rm x",
            "'r'm x",
            "ls; rm x",
            "ls && /usr/bin/rm x",
            "ls | rm x",
            "sudo rm x",
            "su -c 'rm x'",
            "ls $(rm x)",
            "echo `rm x`",
            "time rm x",
        ] {
            assert!(!runs(&exec, command), "{command}");
        }
        // A program that runs another gets round the list: it is a guardrail.
        assert!(runs(&exec, "env rm x"));
        // Without the list nothing is read.
        assert_eq!(any_but(&[]).decide("echo $(id) > f", false), Ok(None));
    }

    #[test]
    fn sudo_runs_only_allowed_commands_and_only_without_a_password() {
        let mut exec = patterns(&["systemctl restart nginx"]);
        assert!(!runs(&exec, "sudo -n systemctl restart nginx"));
        exec.sudo = true;
        assert!(runs(&exec, "sudo -n systemctl restart nginx"));
        assert!(runs(&exec, "sudo -n -- systemctl restart nginx"));
        assert!(runs(&exec, "systemctl restart nginx"));
        for command in [
            "sudo systemctl restart nginx",
            "sudo -n -i",
            "sudo -n -s",
            "sudo -i",
            "sudo -n -u postgres systemctl restart nginx",
            "sudo -n LD_PRELOAD=x systemctl restart nginx",
            "sudo -n sudo -n systemctl restart nginx",
            "sudo -n su",
            "/tmp/sudo -n systemctl restart nginx",
            "doas systemctl restart nginx",
            "sudo -n reboot",
        ] {
            assert!(!runs(&exec, command), "{command}");
        }
    }

    #[test]
    fn scp_is_allowed_by_direction() {
        let download = SshExecControl {
            scp_download: true,
            ..Default::default()
        };
        assert!(runs(&download, "scp -f /etc/hosts"));
        assert!(runs(&download, "scp -v -r -p -d -f -- '/srv/a b'"));
        for command in [
            "scp -t /etc/hosts",
            "scp -f",
            "scp -f -t /x",
            "scp -f -S sh /x",
            "scp -f -oProxyCommand=id /x",
            "scp /etc/passwd evil:/tmp",
            "scp -f /x; id",
            "/tmp/scp -f /x",
            "id",
        ] {
            assert!(!runs(&download, command), "{command}");
        }
        let upload = SshExecControl {
            scp_upload: true,
            ..Default::default()
        };
        assert!(runs(&upload, "scp -t /tmp/x"));
        assert!(!runs(&upload, "scp -f /tmp/x"));
    }

    #[test]
    fn patterns_that_could_not_work_are_refused_when_saved() {
        let save = |exec: SshExecControl| {
            SshControlRules {
                exec,
                ..Default::default()
            }
            .validate()
        };
        assert_eq!(
            save(patterns(&["ls **", "cat /var/log/*", "a '*'"])),
            Ok(())
        );
        for pattern in [
            "", "*", "sys* x", "a *.log", "a x*y", "a ** b", "a | b", "a > f", "sudo ls", "su -",
            "A=1 ls", "a $X",
        ] {
            assert!(save(patterns(&[pattern])).is_err(), "{pattern:?}");
        }
        for program in ["", "a b", "/bin/rm", "r*"] {
            assert!(save(any_but(&[program])).is_err(), "{program:?}");
        }
        let mut exec = any_but(&["rm"]);
        exec.pipes = true;
        assert!(save(exec).is_err());
    }

    #[test]
    fn a_denied_command_that_could_not_be_matched_is_not_saved() {
        let save = |exec: SshExecControl| {
            SshControlRules {
                exec,
                ..Default::default()
            }
            .validate()
        };
        let mut exec = patterns(&["rm **"]);
        exec.denied = owned(&["rm -rf /*"]);
        assert!(save(exec.clone()).is_err());
        exec.denied = owned(&["rm -rf '/*'"]);
        assert_eq!(save(exec), Ok(()));
        // Nothing is read here, so the bytes are all that is compared.
        let mut any = any_but(&[]);
        any.denied = owned(&["rm -rf /*"]);
        assert_eq!(save(any), Ok(()));
    }

    #[test]
    fn rules_without_the_newer_fields_are_stored_as_before() {
        let stored = serde_json::to_value(listed(&["id"], &[])).expect("serializable");
        assert_eq!(
            stored["exec"],
            json!({"mode": "list", "commands": ["id"], "denied": []})
        );
    }

    #[test]
    fn only_sftp_is_an_allowable_subsystem() {
        let rules = SshControlRules {
            sftp: true,
            ..Default::default()
        };
        assert!(rules.allows(&SshRequest::Subsystem("sftp")));
        assert!(!rules.allows(&SshRequest::Subsystem("netconf")));
    }

    fn files(read_only: bool, paths: &[&str], denied: &[&str]) -> SshControlRules {
        SshControlRules {
            sftp: true,
            sftp_read_only: read_only,
            sftp_paths: owned(paths),
            sftp_denied_paths: owned(denied),
            ..Default::default()
        }
    }

    #[test]
    fn file_paths_are_matched_by_whole_components() {
        let rules = files(false, &["/srv/app/", "/var/log"], &["/srv/app/secrets"]);
        let allows = |path: &str| {
            rules
                .decide_file(SftpAccess::Read, Some(path.as_bytes()))
                .is_ok()
        };
        for path in [
            "/srv/app",
            "/srv/app/x",
            "/var/log/a/b",
            "/srv/app/secrets2",
        ] {
            assert!(allows(path), "{path}");
        }
        for path in [
            "/",
            "/srv",
            "/srv/application",
            "/var/logs",
            "/etc/passwd",
            "/srv/app/secrets",
            "/srv/app/secrets/key",
        ] {
            assert!(!allows(path), "{path}");
        }
        // A directory holding a denied path cannot be moved or removed.
        let moving = |path: &[u8]| rules.decide_file(SftpAccess::Replace, Some(path));
        assert_eq!(moving(b"/srv/app"), Err(RuleRefusal::SftpPath));
        assert_eq!(moving(b"/srv/app/other"), Ok(()));
        // A doubled slash, stored or asked for, names the same place.
        let doubled = files(false, &[], &["/srv//app/secrets"]);
        for (rules, path) in [
            (&doubled, &b"/srv/app/secrets/key"[..]),
            (&rules, &b"//srv/app/secrets"[..]),
        ] {
            assert_eq!(
                rules.decide_file(SftpAccess::Read, Some(path)),
                Err(RuleRefusal::SftpPath)
            );
        }
        // The root as a path covers everything.
        assert!(
            files(false, &["/"], &[])
                .decide_file(SftpAccess::Write, Some(b"/etc/x"))
                .is_ok()
        );
    }

    #[test]
    fn read_only_file_transfer_only_reads() {
        let rules = files(true, &[], &[]);
        assert!(rules.limits_sftp());
        assert_eq!(rules.decide_file(SftpAccess::Read, Some(b"/etc/x")), Ok(()));
        for access in [SftpAccess::Write, SftpAccess::Replace] {
            assert_eq!(
                rules.decide_file(access, None),
                Err(RuleRefusal::SftpReadOnly)
            );
        }
        assert_eq!(
            rules.decide_file(SftpAccess::Other, None),
            Err(RuleRefusal::SftpUnsupported)
        );
        assert!(rules.allows(&SshRequest::SftpRead("/etc/x")));
        assert!(!rules.allows(&SshRequest::SftpWrite("/etc/x")));
        // Without limits nothing is judged.
        let open = files(false, &[], &[]);
        assert!(!open.limits_sftp());
        assert_eq!(open.decide_file(SftpAccess::Other, None), Ok(()));
    }

    #[test]
    fn with_file_transfer_off_a_shell_or_command_needs_a_proven_shell() {
        let rules = SshControlRules {
            shell: true,
            exec: SshExecControl {
                mode: SshExecMode::Any,
                ..Default::default()
            },
            ..Default::default()
        };
        for request in [SshRequest::Shell, SshRequest::Exec("id")] {
            assert_eq!(
                rules.decide(&request, false),
                Err(RuleRefusal::UnprovenShell)
            );
            assert!(rules.decide(&request, true).is_ok());
        }
    }

    #[test]
    fn limited_file_transfer_needs_a_proven_shell_for_a_shell_or_command() {
        let mut rules = files(true, &[], &[]);
        rules.shell = true;
        rules.exec.mode = SshExecMode::Any;
        for request in [SshRequest::Shell, SshRequest::Exec("id")] {
            assert_eq!(
                rules.decide(&request, false),
                Err(RuleRefusal::UnprovenShell)
            );
            assert!(rules.decide(&request, true).is_ok());
        }
        assert!(rules.allows(&SshRequest::Subsystem("sftp")));
        // Without limits nothing changes.
        rules.sftp_read_only = false;
        assert!(rules.allows(&SshRequest::Shell));
    }

    #[test]
    fn a_console_takes_the_place_of_a_shell_and_needs_commands() {
        let mut rules = listed(&["id"], &[]);
        rules.console = true;
        assert_eq!(rules.validate(), Ok(()));
        assert!(rules.describe().contains("restricted shell"));
        // It is not a shell: a request for one is answered elsewhere.
        assert!(!rules.allows(&SshRequest::Shell));
        rules.shell = true;
        assert!(rules.validate().is_err());
        rules.shell = false;
        rules.exec = SshExecControl::default();
        assert!(rules.validate().is_err());
    }

    #[test]
    fn cd_moves_only_into_listed_directories() {
        let mut rules = listed(&["id"], &[]);
        rules.console = true;
        // Nothing listed: nowhere to move to.
        assert!(!rules.allows_console_directory("/var/log"));
        rules.console_directories = owned(&["/var/log", "/srv/app/"]);
        assert_eq!(rules.validate(), Ok(()));
        for directory in ["/var/log", "/var/log/nginx", "/srv/app", "//var/log"] {
            assert!(rules.allows_console_directory(directory), "{directory}");
        }
        for directory in ["/", "/var", "/var/logs", "/srv", "var/log"] {
            assert!(!rules.allows_console_directory(directory), "{directory}");
        }
        rules.console_directories = owned(&["/"]);
        assert!(rules.allows_console_directory("/etc"));

        rules.console_directories = owned(&["logs"]);
        assert!(rules.validate().is_err());
        // Only the restricted shell has a `cd` to limit.
        rules.console_directories = owned(&["/var/log"]);
        rules.console = false;
        assert!(rules.validate().is_err());
    }

    #[test]
    fn a_pattern_is_completed_up_to_its_first_star() {
        for (pattern, stem) in [
            ("uptime", "uptime"),
            ("systemctl status *", "systemctl status "),
            ("journalctl -u nginx **", "journalctl -u nginx "),
            ("cat /var/log/*", "cat /var/log/"),
            ("grep 'a b' *", "grep 'a b' "),
        ] {
            assert_eq!(pattern_stem(pattern).as_deref(), Some(stem), "{pattern}");
        }
        assert_eq!(pattern_stem("echo \"it's\""), None);
        assert_eq!(pattern_stem("ls $HOME"), None);
    }

    #[test]
    fn file_limits_that_could_not_work_are_refused_when_saved() {
        assert_eq!(files(true, &["/srv"], &["/srv/x/"]).validate(), Ok(()));
        for path in [
            "",
            "srv",
            "~/x",
            "/srv/../etc",
            "/srv/./x",
            "/a\nb",
            "//srv",
            "/srv//x",
        ] {
            assert!(files(false, &[path], &[]).validate().is_err(), "{path:?}");
            assert!(files(false, &[], &[path]).validate().is_err(), "{path:?}");
        }
        let mut without = files(true, &[], &[]);
        without.sftp = false;
        assert!(without.validate().is_err());
    }

    #[test]
    fn environment_variables_match_by_name_or_start() {
        let rules = SshControlRules {
            env: vec!["LANG".into(), "LC_*".into()],
            ..Default::default()
        };
        assert!(rules.allows(&SshRequest::Env("LANG")));
        assert!(rules.allows(&SshRequest::Env("LC_ALL")));
        assert!(!rules.allows(&SshRequest::Env("LANGUAGE")));
        assert!(!rules.allows(&SshRequest::Env("LD_PRELOAD")));
    }

    #[test]
    fn rules_that_are_not_fully_understood_are_unreadable() {
        for value in [
            json!({"version": 2}),
            json!({"shell": true, "sudo": true}),
            json!({"exec": {"mode": "regex"}}),
            json!({"exec": {"mode": "any", "denyed": ["reboot"]}}),
            json!({"forwarding": {"all": true}}),
            json!(null),
        ] {
            assert_eq!(SshControlRules::from_stored(value.clone()), None, "{value}");
        }
    }

    #[test]
    fn validation_catches_rules_that_would_not_do_what_they_say() {
        assert_eq!(SshControlRules::default().validate(), Ok(()));
        assert_eq!(listed(&["id"], &[]).validate(), Ok(()));
        assert!(listed(&[], &[]).validate().is_err());
        assert!(listed(&["id "], &[]).validate().is_err());
        assert!(listed(&["id"], &["reboot\n"]).validate().is_err());
        let mut rules = listed(&["id"], &[]);
        rules.exec.mode = SshExecMode::Any;
        assert!(rules.validate().is_err());
        for pattern in ["", "A=B", "A B", "*A", "A**"] {
            let rules = SshControlRules {
                env: vec![pattern.into()],
                ..Default::default()
            };
            assert!(rules.validate().is_err(), "{pattern:?}");
        }
    }

    #[test]
    fn a_summary_never_repeats_a_command() {
        let summary = listed(&["mysql -psecret"], &["echo token"]).describe();
        assert!(!summary.contains("secret"));
        assert!(!summary.contains("token"));
    }

    #[test]
    fn an_unknown_stored_mode_enforces() {
        assert_eq!(
            ControlPolicyMode::from_stored("monitor"),
            ControlPolicyMode::Monitor
        );
        for value in ["enforce", "", "audit", "MONITOR"] {
            assert_eq!(
                ControlPolicyMode::from_stored(value),
                ControlPolicyMode::Enforce
            );
        }
    }
}
