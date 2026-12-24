//! Command and query control rules: what a connection may *do* once it is allowed to start.
//!
//! One set of rules is stored on a control policy (`control_policies`). Here are the data and
//! the answer to "does this rule set allow this request". Which policies cover a connection
//! and how several combine is `warpgate_core::control_policy`; the SSH side that enforces the
//! answer is `warpgate_protocol_ssh`.
//!
//! * Whatever a rule set does not allow is refused: `{}` allows signing in and nothing else.
//! * Nothing is matched by pattern and no command line is interpreted: a command is allowed
//!   or denied only when it is exactly, byte for byte, an entry of the list.
//! * Unknown fields and versions are errors, so rules written by a newer server are not
//!   half-understood by an older one: they are unreadable, and unreadable rules allow nothing.

use poem_openapi::{Enum, Object};
use serde::{Deserialize, Serialize};

/// The only rule format there is.
pub const CONTROL_RULES_VERSION: u32 = 1;

pub const MAX_CONTROL_COMMANDS: usize = 200;
pub const MAX_CONTROL_COMMAND_LENGTH: usize = 4096;
pub const MAX_CONTROL_ENV_NAMES: usize = 100;
pub const MAX_CONTROL_ENV_NAME_LENGTH: usize = 256;

/// What kind of target a control policy restricts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[oai(rename = "ControlPolicyKind")]
pub enum ControlPolicyKind {
    #[oai(rename = "ssh")]
    Ssh,
    /// Database targets. Not enforced yet, so a policy of this kind cannot be saved.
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
    /// Commands refused even if the rest of the rules would allow them. With `mode` `any`
    /// this is only a guardrail: the same thing written differently is not matched.
    #[oai(default)]
    pub denied: Vec<String>,
}

impl SshExecControl {
    pub fn allows(&self, command: &str) -> bool {
        let listed = |list: &[String]| list.iter().any(|entry| entry == command);
        if listed(&self.denied) {
            return false;
        }
        match self.mode {
            SshExecMode::Any => true,
            SshExecMode::None => false,
            SshExecMode::List => listed(&self.commands),
        }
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
    pub exec: SshExecControl,
    /// File transfer over the SFTP subsystem. Other subsystems are always refused.
    #[oai(default)]
    pub sftp: bool,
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
            exec: SshExecControl::default(),
            sftp: false,
            forwarding: SshForwardingControl::default(),
            env: Vec::new(),
        }
    }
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
            Self::LocalSocketForward(path) | Self::RemoteSocketForward(path) => {
                Some(path.to_owned())
            }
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
        }
    }
}

fn env_name_matches(pattern: &str, name: &str) -> bool {
    pattern
        .strip_suffix('*')
        .map_or_else(|| pattern == name, |start| name.starts_with(start))
}

impl SshControlRules {
    pub fn allows(&self, request: &SshRequest<'_>) -> bool {
        match *request {
            SshRequest::Shell => self.shell,
            SshRequest::Exec(command) => self.exec.allows(command),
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
        }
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
            SshExecMode::List if self.exec.commands.is_empty() => {
                return Err(
                    "List at least one command, or set the command mode to \"none\".".into(),
                );
            }
            SshExecMode::Any | SshExecMode::None if !self.exec.commands.is_empty() => {
                return Err("A list of allowed commands needs the command mode \"list\".".into());
            }
            SshExecMode::None if !self.exec.denied.is_empty() => {
                return Err(
                    "No command is allowed in the command mode \"none\". Remove the denied \
                     commands."
                        .into(),
                );
            }
            _ => {}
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

    /// The rules in words, without any command text.
    pub fn describe(&self) -> String {
        let allowed = |value: bool| if value { "allowed" } else { "refused" };
        let commands = match self.exec.mode {
            SshExecMode::None => "none".to_owned(),
            SshExecMode::Any if self.exec.denied.is_empty() => "any".to_owned(),
            SshExecMode::Any => format!("any, {} denied", self.exec.denied.len()),
            SshExecMode::List => format!(
                "{} listed, {} denied",
                self.exec.commands.len(),
                self.exec.denied.len()
            ),
        };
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
        format!(
            "shell {}; commands: {commands}; SFTP {}; forwarding: {forwarding}; environment \
             variables: {}",
            allowed(self.shell),
            allowed(self.sftp),
            self.env.len()
        )
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn listed(commands: &[&str], denied: &[&str]) -> SshControlRules {
        SshControlRules {
            exec: SshExecControl {
                mode: SshExecMode::List,
                commands: commands.iter().map(|&c| c.to_owned()).collect(),
                denied: denied.iter().map(|&c| c.to_owned()).collect(),
            },
            ..Default::default()
        }
    }

    const EVERY_REQUEST: [SshRequest<'static>; 10] = [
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
        let rules = listed(&["systemctl status nginx"], &[]);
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
                commands: vec![],
                denied: vec!["reboot".into()],
            },
            ..Default::default()
        };
        assert!(!any.allows(&SshRequest::Exec("reboot")));
        assert!(any.allows(&SshRequest::Exec("uptime")));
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
