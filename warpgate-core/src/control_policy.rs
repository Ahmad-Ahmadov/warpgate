//! Command and query control: what a connection may do once Access Control has let it start.
//!
//! A control policy covers some connections (by user, access group, target, account and target
//! group: every one that is set has to match) and says what they may do. Policies only
//! restrict, and never grant access:
//!
//! * No enabled policy covers a connection: nothing changes.
//! * Several `enforce` policies cover it: a request goes through only if **every one** allows
//!   it, so allowlists intersect and any denial wins.
//! * `monitor` policies never block; what they would have refused is audited.
//! * What cannot be loaded or read refuses the connection: the policies, or the rules of an
//!   enforcing one.
//!
//! The policies are read once, when the connection to the target is set up, so a change
//! applies to connections made after it.
//!
//! The rules themselves are `warpgate_common::SshControlRules`; the SSH side that asks before
//! it does anything is `warpgate_protocol_ssh`. Database policies are in [`database`].

use std::collections::{HashMap, HashSet};

use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbErr,
    EntityTrait, QueryFilter, QueryOrder, Set,
};
use time::OffsetDateTime;
use tracing::{error, warn};
use uuid::Uuid;
use warpgate_common::{
    ControlPolicyKind, ControlPolicyMode, DatabaseControlRules, RoleId, RuleRefusal, SftpAccess,
    SshControlRules, SshExecControl, SshExecMode, SshRequest, TargetGroupId, TargetId, UserId,
    UserSessionId,
};
use warpgate_db_entities::Target::TargetKind;
use warpgate_db_entities::{
    ControlPolicy, Role, Target, TargetAccount, TargetGroup, TargetSession, User,
    UserRoleAssignment, UserSession,
};

use crate::access_policy::{self, PolicyScope};
use crate::logging::AuditEvent;

mod database;
pub use database::*;

#[derive(Debug, thiserror::Error)]
pub enum ControlPolicyError {
    /// Something to fix before it can be saved; the text says what.
    #[error("{0}")]
    Invalid(String),
    #[error("policy not found")]
    NotFound,
    #[error("{0}")]
    Conflict(String),
    #[error(transparent)]
    Database(#[from] DbErr),
}

/// Who and what a control policy covers. Every field that is set has to match a connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ControlScope {
    pub user_id: Option<Uuid>,
    /// An access group: a role.
    pub role_id: Option<Uuid>,
    pub target_id: Option<Uuid>,
    pub target_account_id: Option<Uuid>,
    pub target_group_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct ControlPolicyData {
    pub name: String,
    pub description: String,
    pub kind: ControlPolicyKind,
    pub mode: ControlPolicyMode,
    pub enabled: bool,
    pub scope: ControlScope,
    /// The rules, for the SSH kind.
    pub ssh: Option<SshControlRules>,
    /// The rules, for the database kind.
    pub database: Option<DatabaseControlRules>,
}

/// The target kinds a policy of `kind` can cover.
pub const fn covers_target_kind(kind: ControlPolicyKind, target: &TargetKind) -> bool {
    match kind {
        ControlPolicyKind::Ssh => matches!(target, TargetKind::Ssh),
        ControlPolicyKind::Database => {
            matches!(target, TargetKind::MySql | TargetKind::Postgres)
        }
    }
}

// ---------------------------------------------------------------------------------------
// On a connection
// ---------------------------------------------------------------------------------------

/// Whose connection it is, to find its policies and to say who was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlSubject {
    pub user_id: Uuid,
    pub username: String,
    pub target_id: Uuid,
    pub target_name: String,
    pub account_id: Option<Uuid>,
    /// The name signed in with on the target.
    pub account: Option<String>,
    /// The target is marked as running a POSIX shell, so a command can be read and
    /// forwarded as it was read.
    pub posix_shell: bool,
}

/// One policy, as it applies to a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedControlPolicy {
    pub id: Uuid,
    pub name: String,
    pub mode: ControlPolicyMode,
    /// `None`: stored rules that cannot be read, which allow nothing.
    pub rules: Option<SshControlRules>,
}

impl AppliedControlPolicy {
    /// What this policy says about `request`; see [`SshControlRules::decide`].
    pub fn decide(
        &self,
        request: &SshRequest<'_>,
        posix_shell: bool,
    ) -> Result<Option<String>, RuleRefusal> {
        self.rules
            .as_ref()
            .map_or(Err(RuleRefusal::NotAllowed), |rules| {
                rules.decide(request, posix_shell)
            })
    }

    /// What this policy says about a file operation that does all of `checks`.
    pub fn decide_files(&self, checks: &[(SftpAccess, Option<&[u8]>)]) -> Result<(), RuleRefusal> {
        let Some(rules) = &self.rules else {
            return Err(RuleRefusal::NotAllowed);
        };
        checks
            .iter()
            .try_for_each(|&(access, path)| rules.decide_file(access, path))
    }
}

impl From<ControlPolicy::Model> for AppliedControlPolicy {
    fn from(policy: ControlPolicy::Model) -> Self {
        Self {
            id: policy.id,
            mode: ControlPolicyMode::from_stored(&policy.mode),
            rules: SshControlRules::from_stored(policy.rules),
            name: policy.name,
        }
    }
}

/// Why a request was refused, in words for the person who made it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ControlRefusal(pub String);

/// What the restricted shell tells the person using it: what they may run, and where `cd`
/// takes them. Holds command lines, so it is for that person only and is not logged.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ConsoleGuide {
    /// Nothing limits which commands run, beyond what is denied.
    pub any_command: bool,
    /// Allowed as written.
    pub commands: Vec<String>,
    /// Allowed by their words.
    pub patterns: Vec<String>,
    /// Allowed commands may be joined with `|`.
    pub pipes: bool,
    /// Allowed commands may be joined with `;`, `&&` and `||`.
    pub sequences: bool,
    /// Allowed commands may be run as `sudo -n`.
    pub sudo: bool,
    /// Where `cd` may move to.
    pub directories: Vec<String>,
    /// More than one policy has to allow each command.
    pub several_policies: bool,
}

/// The restrictions on one connection.
#[derive(Clone)]
pub struct ConnectionControls {
    subject: ControlSubject,
    /// By name, so that the same policy is named every time.
    policies: Vec<AppliedControlPolicy>,
}

/// Names the policies and leaves their rules out, which hold command lines.
impl std::fmt::Debug for ConnectionControls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionControls")
            .field(
                "policies",
                &self
                    .policies
                    .iter()
                    .map(|policy| &policy.name)
                    .collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl ConnectionControls {
    pub fn new(subject: ControlSubject, mut policies: Vec<AppliedControlPolicy>) -> Self {
        policies.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        Self { subject, policies }
    }

    /// The policies covering the connection, enforced and monitored.
    pub fn policies(&self) -> &[AppliedControlPolicy] {
        &self.policies
    }

    /// The first enforcing policy whose rules cannot be read. No connection is set up under
    /// one.
    pub fn unreadable(&self) -> Option<&AppliedControlPolicy> {
        self.policies
            .iter()
            .find(|policy| policy.mode == ControlPolicyMode::Enforce && policy.rules.is_none())
    }

    /// Whether `policy`, one of this connection's, allows `request`.
    pub fn allows(&self, policy: &AppliedControlPolicy, request: &SshRequest<'_>) -> bool {
        policy.decide(request, self.subject.posix_shell).is_ok()
    }

    /// The first enforcing policy that does not allow `request`. Records nothing.
    pub fn refused_by(&self, request: &SshRequest<'_>) -> Option<&AppliedControlPolicy> {
        self.policies.iter().find(|policy| {
            policy.mode == ControlPolicyMode::Enforce && !self.allows(policy, request)
        })
    }

    /// The monitored policies that would refuse `request` if they were enforced.
    pub fn would_be_refused_by<'a>(
        &'a self,
        request: SshRequest<'a>,
    ) -> impl Iterator<Item = &'a AppliedControlPolicy> {
        self.policies.iter().filter(move |policy| {
            policy.mode == ControlPolicyMode::Monitor && !self.allows(policy, &request)
        })
    }

    /// Whether a request for a shell gets the restricted console instead: an enforced policy
    /// refuses a shell, and every enforced one allows a shell or offers the console. A
    /// monitored policy never changes what runs.
    pub fn console_instead_of_shell(&self) -> bool {
        let mut refused = false;
        let covered = self
            .policies
            .iter()
            .filter(|policy| policy.mode == ControlPolicyMode::Enforce)
            .all(|policy| {
                let shell = self.allows(policy, &SshRequest::Shell);
                refused |= !shell;
                shell || policy.rules.as_ref().is_some_and(|rules| rules.console)
            });
        refused && covered
    }

    /// Where the connection goes, for a prompt: the target, and the account on it if named.
    pub fn connected_to(&self) -> String {
        match &self.subject.account {
            Some(account) => format!("{account}@{}", self.subject.target_name),
            None => self.subject.target_name.clone(),
        }
    }

    fn enforced(&self) -> impl Iterator<Item = &AppliedControlPolicy> {
        self.policies
            .iter()
            .filter(|policy| policy.mode == ControlPolicyMode::Enforce)
    }

    /// The enforced policies that refuse a full shell, and so say where the restricted one may
    /// move. One that allows a full shell does not limit directories.
    fn limiting_directories(&self) -> impl Iterator<Item = &AppliedControlPolicy> {
        self.enforced()
            .filter(|policy| !policy.rules.as_ref().is_some_and(|rules| rules.shell))
    }

    /// What the restricted shell tells the person using it. Records nothing.
    pub fn console_guide(&self) -> ConsoleGuide {
        let rules = || self.enforced().filter_map(|policy| policy.rules.as_ref());
        // Without a POSIX shell nothing is read, so nothing that needs reading is offered.
        let reads = self.subject.posix_shell;
        let by_words = |allows: fn(&SshExecControl) -> bool| {
            reads && rules().all(|r| r.exec.mode == SshExecMode::Any || allows(&r.exec))
        };
        let listed = || rules().filter(|r| r.exec.mode == SshExecMode::List);
        let each_once = |mut list: Vec<String>| {
            list.retain(|entry| !entry.chars().any(char::is_control));
            list.sort();
            list.dedup();
            list
        };
        let commands: Vec<String> = listed()
            .flat_map(|r| r.exec.commands.iter())
            .filter(|command| self.check(&SshRequest::Exec(command)).is_ok())
            .cloned()
            .collect();
        let patterns: Vec<String> = listed()
            .filter(|_| reads)
            .flat_map(|r| r.exec.patterns.iter().cloned())
            .collect();
        let directories: Vec<String> = self
            .limiting_directories()
            .filter_map(|policy| policy.rules.as_ref())
            .flat_map(|r| r.console_directories.iter())
            .filter(|directory| reads && self.every_policy_allows_directory(directory))
            .cloned()
            .collect();
        ConsoleGuide {
            any_command: rules().all(|r| r.exec.mode == SshExecMode::Any),
            commands: each_once(commands),
            patterns: each_once(patterns),
            pipes: by_words(|exec| exec.pipes),
            sequences: by_words(|exec| exec.sequences),
            sudo: by_words(|exec| exec.sudo),
            directories: each_once(directories),
            several_policies: self.enforced().count() > 1,
        }
    }

    fn every_policy_allows_directory(&self, directory: &str) -> bool {
        self.limiting_directories().all(|policy| {
            policy
                .rules
                .as_ref()
                .is_some_and(|rules| rules.allows_console_directory(directory))
        })
    }

    /// Whether the restricted shell's `cd` may go to `directory`, which is where the target
    /// said it leads; without one, whether it may move at all. A refusal is recorded.
    pub fn admit_directory(
        &self,
        session_id: Uuid,
        channel: Uuid,
        directory: Option<&str>,
    ) -> Result<(), ControlRefusal> {
        let posix_shell = self.subject.posix_shell;
        let refused_by = self.limiting_directories().find(|policy| {
            let Some(rules) = &policy.rules else {
                return true;
            };
            !posix_shell
                || directory.map_or_else(
                    || rules.console_directories.is_empty(),
                    |directory| !rules.allows_console_directory(directory),
                )
        });
        let Some(policy) = refused_by else {
            // There has to be one that allows it.
            return match self.limiting_directories().next() {
                Some(_) => Ok(()),
                None => Err(ControlRefusal("cd: no policy allows it here.".into())),
            };
        };
        self.emit_refusal(
            session_id,
            Some(channel),
            "cd",
            directory.map(str::to_owned),
            policy,
        );
        let why = if !posix_shell {
            "this target is not marked as having a POSIX shell"
        } else if directory.is_some() {
            "it does not allow that directory"
        } else {
            "it keeps every command in the home directory"
        };
        Err(ControlRefusal(format!(
            "cd: the policy \"{}\" does not allow it: {why}.",
            policy.name
        )))
    }

    /// Whether the enforced policies allow `request`, with the reason if not. Records nothing.
    ///
    /// `Ok(Some(..))` is the command to send in place of the one asked for: a policy allowed
    /// it by reading it, and only what was read may reach the target. Monitored policies
    /// never change what is sent.
    pub fn check(&self, request: &SshRequest<'_>) -> Result<Option<String>, ControlRefusal> {
        let mut forward = None;
        for policy in &self.policies {
            if policy.mode != ControlPolicyMode::Enforce {
                continue;
            }
            match policy.decide(request, self.subject.posix_shell) {
                // Every rewrite of one command is the same.
                Ok(rewritten) => forward = forward.or(rewritten),
                Err(why) => return Err(refusal(policy, request, &why)),
            }
        }
        Ok(forward)
    }

    /// Decide a request that is being made, and record what was refused or would have been.
    pub fn admit(
        &self,
        session_id: Uuid,
        channel: Option<Uuid>,
        request: &SshRequest<'_>,
    ) -> Result<Option<String>, ControlRefusal> {
        for policy in self.would_be_refused_by(*request) {
            self.record(session_id, channel, request, policy);
        }
        if let Some(policy) = self.refused_by(request) {
            self.record(session_id, channel, request, policy);
        }
        self.check(request)
    }

    /// The policies holding file transfer to something.
    fn file_policies(&self) -> impl Iterator<Item = &AppliedControlPolicy> {
        self.policies.iter().filter(|policy| {
            policy
                .rules
                .as_ref()
                .is_some_and(SshControlRules::limits_sftp)
        })
    }

    /// Whether any policy, enforced or monitored, holds file transfer to something.
    pub fn limits_sftp(&self) -> bool {
        self.file_policies().next().is_some()
    }

    /// Whether such a policy is enforced, so that file transfer can be refused.
    pub fn enforces_sftp_limits(&self) -> bool {
        self.file_policies()
            .any(|policy| policy.mode == ControlPolicyMode::Enforce)
    }

    /// Whether judging a file operation needs to know where its paths lead.
    pub fn limits_sftp_paths(&self) -> bool {
        self.file_policies().any(|policy| {
            policy.rules.as_ref().is_some_and(|rules| {
                !rules.sftp_paths.is_empty() || !rules.sftp_denied_paths.is_empty()
            })
        })
    }

    /// The denied paths of the policies limiting file transfer, each once.
    pub fn denied_file_paths(&self) -> Vec<String> {
        let mut paths = self
            .file_policies()
            .filter_map(|policy| policy.rules.as_ref())
            .flat_map(|rules| rules.sftp_denied_paths.iter().cloned())
            .collect::<Vec<_>>();
        paths.sort();
        paths.dedup();
        paths
    }

    /// Denies, beside each written path, where the target says it really leads: `aliases` are
    /// pairs of the two. Adds to what is denied and never to what is allowed.
    pub fn deny_also(&mut self, aliases: &[(String, String)]) {
        for rules in self.policies.iter_mut().filter_map(|p| p.rules.as_mut()) {
            let more = aliases
                .iter()
                .filter(|(written, _)| rules.sftp_denied_paths.contains(written))
                .map(|(_, leads_to)| leads_to.clone())
                .collect::<Vec<_>>();
            rules.sftp_denied_paths.extend(more);
        }
    }

    /// The policies that do not allow a file operation doing all of `checks`: the first
    /// enforced one, and every monitored one. Records nothing.
    pub fn file_refusals(
        &self,
        checks: &[(SftpAccess, Option<&[u8]>)],
    ) -> Vec<(&AppliedControlPolicy, RuleRefusal)> {
        let mut enforced = false;
        self.file_policies()
            .filter_map(|policy| {
                let why = policy.decide_files(checks).err()?;
                if policy.mode == ControlPolicyMode::Enforce
                    && std::mem::replace(&mut enforced, true)
                {
                    return None;
                }
                Some((policy, why))
            })
            .collect()
    }

    /// Record one of [`Self::file_refusals`]. `detail` says what was done to which paths,
    /// never what is in a file.
    pub fn record_file_refusal(
        &self,
        session_id: Uuid,
        channel: Uuid,
        detail: String,
        policy: &AppliedControlPolicy,
    ) {
        self.emit_refusal(session_id, Some(channel), "sftp", Some(detail), policy);
    }

    fn record(
        &self,
        session_id: Uuid,
        channel: Option<Uuid>,
        request: &SshRequest<'_>,
        policy: &AppliedControlPolicy,
    ) {
        self.emit_refusal(
            session_id,
            channel,
            request.kind().as_str(),
            request.recordable_detail(),
            policy,
        );
    }

    fn emit_refusal(
        &self,
        session_id: Uuid,
        channel: Option<Uuid>,
        request: &str,
        detail: Option<String>,
        policy: &AppliedControlPolicy,
    ) {
        AuditEvent::CommandControlRefused {
            session_id,
            user_id: self.subject.user_id,
            username: self.subject.username.clone(),
            target_id: self.subject.target_id,
            target_name: self.subject.target_name.clone(),
            account: self.subject.account.clone(),
            channel_id: channel,
            request: request.to_owned(),
            detail,
            policy_id: policy.id,
            policy_name: policy.name.clone(),
            enforced: policy.mode == ControlPolicyMode::Enforce,
        }
        .emit();
    }
}

fn refusal(
    policy: &AppliedControlPolicy,
    request: &SshRequest<'_>,
    why: &RuleRefusal,
) -> ControlRefusal {
    let what = request.describe();
    let because = why
        .reason()
        .map(|reason| format!(": {reason}"))
        .unwrap_or_default();
    let name = &policy.name;
    ControlRefusal(if policy.rules.is_none() {
        format!(
            "Warpgate refused {what}: it cannot read the rules of the policy \"{name}\". Ask \
             an administrator to save that policy again."
        )
    } else {
        format!(
            "The policy \"{name}\" does not allow {what} on this target{because}. Ask an \
             administrator if you need it."
        )
    })
}

fn unset_or(column: ControlPolicy::Column, ids: impl IntoIterator<Item = Uuid>) -> Condition {
    let ids = ids.into_iter().collect::<Vec<_>>();
    let unset = Condition::any().add(column.is_null());
    if ids.is_empty() {
        unset
    } else {
        unset.add(column.is_in(ids))
    }
}

/// The enabled policies of `kind` that cover a connection by `user_id` to `target_id` signed
/// in as `account_id`.
pub async fn applicable_policies(
    db: &DatabaseConnection,
    kind: ControlPolicyKind,
    user_id: Uuid,
    target_id: Uuid,
    account_id: Option<Uuid>,
) -> Result<Vec<ControlPolicy::Model>, DbErr> {
    let enabled = ControlPolicy::Entity::find()
        .filter(ControlPolicy::Column::Enabled.eq(true))
        .filter(ControlPolicy::Column::Kind.eq(kind.as_str()));
    // Nothing to look anything else up for.
    if enabled.clone().one(db).await?.is_none() {
        return Ok(vec![]);
    }

    let role_ids = UserRoleAssignment::Entity::find_active()
        .filter(UserRoleAssignment::Column::UserId.eq(user_id))
        .all(db)
        .await?
        .into_iter()
        .map(|assignment| assignment.role_id.0)
        .collect::<Vec<_>>();
    let group_id = Target::Entity::find_by_id(TargetId(target_id))
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("the target".into()))?
        .group_id
        .map(|id| id.0);

    enabled
        .filter(unset_or(ControlPolicy::Column::UserId, [user_id]))
        .filter(unset_or(ControlPolicy::Column::RoleId, role_ids))
        .filter(unset_or(ControlPolicy::Column::TargetId, [target_id]))
        .filter(unset_or(ControlPolicy::Column::TargetAccountId, account_id))
        .filter(unset_or(ControlPolicy::Column::TargetGroupId, group_id))
        .order_by_asc(ControlPolicy::Column::Name)
        .order_by_asc(ControlPolicy::Column::Id)
        .all(db)
        .await
}

/// The restrictions on an SSH connection that is about to be set up, or why it must not be.
/// A refusal is audited.
pub async fn controls_for_connection(
    db: &DatabaseConnection,
    subject: ControlSubject,
) -> Result<ConnectionControls, ControlRefusal> {
    let controls = match connection_controls(db, subject.clone()).await {
        Ok(controls) => controls,
        Err(error) => {
            error!(user = %subject.username, target = %subject.target_name, %error, "Could not load the command control policies, not connecting");
            record_refused_connection(&subject, None);
            return Err(ControlRefusal(
                "Warpgate could not load the command control policies, so it did not connect. \
                 Try again, or ask an administrator to check the server log."
                    .into(),
            ));
        }
    };
    if let Some(policy) = controls.unreadable() {
        record_refused_connection(&subject, Some(policy));
        return Err(ControlRefusal(format!(
            "Warpgate cannot read the rules of the policy \"{}\", so it did not connect. Ask an \
             administrator to save that policy again.",
            policy.name
        )));
    }
    Ok(controls)
}

fn record_refused_connection(subject: &ControlSubject, policy: Option<&AppliedControlPolicy>) {
    AuditEvent::CommandControlConnectionRefused {
        user_id: subject.user_id,
        username: subject.username.clone(),
        target_id: subject.target_id,
        target_name: subject.target_name.clone(),
        account: subject.account.clone(),
        policy_id: policy.map(|policy| policy.id),
        policy_name: policy.map(|policy| policy.name.clone()),
    }
    .emit();
}

/// The restrictions on an SSH connection, read now. Records nothing: to set a connection up,
/// use [`controls_for_connection`].
pub async fn connection_controls(
    db: &DatabaseConnection,
    subject: ControlSubject,
) -> Result<ConnectionControls, DbErr> {
    let policies = applicable_policies(
        db,
        ControlPolicyKind::Ssh,
        subject.user_id,
        subject.target_id,
        subject.account_id,
    )
    .await?
    .into_iter()
    .map(AppliedControlPolicy::from)
    .collect();
    Ok(ConnectionControls::new(subject, policies))
}

// ---------------------------------------------------------------------------------------
// Administration
// ---------------------------------------------------------------------------------------

pub const fn scope_of(policy: &ControlPolicy::Model) -> ControlScope {
    ControlScope {
        user_id: policy.user_id,
        role_id: policy.role_id,
        target_id: policy.target_id,
        target_account_id: policy.target_account_id,
        target_group_id: policy.target_group_id,
    }
}

/// Who and what a policy covers, in words, for the audit log.
pub async fn describe_scope(db: &DatabaseConnection, scope: ControlScope) -> String {
    let mut parts = vec![];
    let named = access_policy::describe_scope(
        db,
        PolicyScope {
            user_id: scope.user_id,
            role_id: scope.role_id,
            target_id: scope.target_id,
            target_account_id: scope.target_account_id,
        },
    )
    .await;
    if !named.is_empty() {
        parts.push(named);
    }
    if let Some(id) = scope.target_group_id {
        let name = TargetGroup::Entity::find_by_id(TargetGroupId(id))
            .one(db)
            .await
            .ok()
            .flatten()
            .map_or_else(|| "a deleted group".to_owned(), |group| group.name);
        parts.push(format!("target group {name}"));
    }
    parts.join(", ")
}

async fn validate_scope(
    db: &DatabaseConnection,
    kind: ControlPolicyKind,
    scope: ControlScope,
) -> Result<(), ControlPolicyError> {
    let invalid = |message: &str| Err(ControlPolicyError::Invalid(message.into()));
    if scope == ControlScope::default() {
        return invalid(
            "Choose who or what the policy covers: a user, an access group, a target or a \
             target group.",
        );
    }
    if let Some(id) = scope.user_id
        && User::Entity::find_by_id(UserId(id))
            .one(db)
            .await?
            .is_none()
    {
        return invalid("The user does not exist.");
    }
    if let Some(id) = scope.role_id
        && Role::Entity::find_by_id(RoleId(id))
            .one(db)
            .await?
            .is_none()
    {
        return invalid("The access group does not exist.");
    }
    if let Some(id) = scope.target_id {
        match Target::Entity::find_by_id(TargetId(id)).one(db).await? {
            None => return invalid("The target does not exist."),
            Some(target) if !covers_target_kind(kind, &target.kind) => {
                return invalid(match kind {
                    ControlPolicyKind::Ssh => {
                        "SSH rules only apply to SSH targets. Choose an SSH target."
                    }
                    ControlPolicyKind::Database => {
                        "Database rules only apply to PostgreSQL and MySQL targets."
                    }
                });
            }
            Some(_) => {}
        }
    }
    if let Some(account_id) = scope.target_account_id {
        let Some(target_id) = scope.target_id else {
            return invalid("An account belongs to a target: choose the target as well.");
        };
        let account = TargetAccount::Entity::find_by_id(account_id)
            .one(db)
            .await?;
        if account.is_none_or(|account| account.target_id != target_id) {
            return invalid("The account is not one of the target's.");
        }
    }
    if let Some(id) = scope.target_group_id
        && TargetGroup::Entity::find_by_id(TargetGroupId(id))
            .one(db)
            .await?
            .is_none()
    {
        return invalid("The target group does not exist.");
    }
    Ok(())
}

/// Checks a policy and returns its rules as they are stored.
async fn validate_policy(
    db: &DatabaseConnection,
    data: &ControlPolicyData,
    own_id: Option<Uuid>,
) -> Result<serde_json::Value, ControlPolicyError> {
    let name = data.name.trim();
    if name.is_empty() || name.chars().count() > 256 || name.chars().any(char::is_control) {
        return Err(ControlPolicyError::Invalid(
            "Give the policy a name of up to 256 characters.".into(),
        ));
    }
    let rules = match data.kind {
        ControlPolicyKind::Ssh => {
            let Some(rules) = &data.ssh else {
                return Err(ControlPolicyError::Invalid(
                    "Give the policy its SSH rules.".into(),
                ));
            };
            rules.validate().map_err(ControlPolicyError::Invalid)?;
            serde_json::to_value(rules)
        }
        ControlPolicyKind::Database => {
            let Some(rules) = &data.database else {
                return Err(ControlPolicyError::Invalid(
                    "Give the policy its database rules.".into(),
                ));
            };
            rules.validate().map_err(ControlPolicyError::Invalid)?;
            serde_json::to_value(rules)
        }
    };
    validate_scope(db, data.kind, data.scope).await?;
    let clash = ControlPolicy::Entity::find()
        .all(db)
        .await?
        .into_iter()
        .any(|policy| Some(policy.id) != own_id && policy.name.eq_ignore_ascii_case(name));
    if clash {
        return Err(ControlPolicyError::Conflict(
            "Another policy has this name.".into(),
        ));
    }
    rules
        .map_err(|error| ControlPolicyError::Invalid(format!("The rules cannot be saved: {error}")))
}

pub async fn list_policies(db: &DatabaseConnection) -> Result<Vec<ControlPolicy::Model>, DbErr> {
    ControlPolicy::Entity::find()
        .order_by_asc(ControlPolicy::Column::Name)
        .all(db)
        .await
}

pub async fn find_policy(
    db: &DatabaseConnection,
    id: Uuid,
) -> Result<Option<ControlPolicy::Model>, DbErr> {
    ControlPolicy::Entity::find_by_id(id).one(db).await
}

pub async fn create_policy(
    db: &DatabaseConnection,
    data: ControlPolicyData,
    actor: Option<Uuid>,
) -> Result<ControlPolicy::Model, ControlPolicyError> {
    let rules = validate_policy(db, &data, None).await?;
    let now = OffsetDateTime::now_utc();
    Ok(ControlPolicy::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set(data.name.trim().to_owned()),
        description: Set(data.description.trim().to_owned()),
        kind: Set(data.kind.as_str().to_owned()),
        mode: Set(data.mode.as_str().to_owned()),
        enabled: Set(data.enabled),
        user_id: Set(data.scope.user_id),
        role_id: Set(data.scope.role_id),
        target_id: Set(data.scope.target_id),
        target_account_id: Set(data.scope.target_account_id),
        target_group_id: Set(data.scope.target_group_id),
        rules: Set(rules),
        created_by: Set(actor),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(db)
    .await?)
}

pub async fn update_policy(
    db: &DatabaseConnection,
    id: Uuid,
    data: ControlPolicyData,
) -> Result<ControlPolicy::Model, ControlPolicyError> {
    let existing = find_policy(db, id)
        .await?
        .ok_or(ControlPolicyError::NotFound)?;
    let rules = validate_policy(db, &data, Some(id)).await?;
    let mut model: ControlPolicy::ActiveModel = existing.into();
    model.name = Set(data.name.trim().to_owned());
    model.description = Set(data.description.trim().to_owned());
    model.kind = Set(data.kind.as_str().to_owned());
    model.mode = Set(data.mode.as_str().to_owned());
    model.enabled = Set(data.enabled);
    model.user_id = Set(data.scope.user_id);
    model.role_id = Set(data.scope.role_id);
    model.target_id = Set(data.scope.target_id);
    model.target_account_id = Set(data.scope.target_account_id);
    model.target_group_id = Set(data.scope.target_group_id);
    model.rules = Set(rules);
    model.updated_at = Set(OffsetDateTime::now_utc());
    Ok(model.update(db).await?)
}

pub async fn delete_policy(
    db: &DatabaseConnection,
    id: Uuid,
) -> Result<ControlPolicy::Model, ControlPolicyError> {
    let existing = find_policy(db, id)
        .await?
        .ok_or(ControlPolicyError::NotFound)?;
    ControlPolicy::Entity::delete_by_id(id).exec(db).await?;
    Ok(existing)
}

/// The open sessions a scope of `kind` covers and whose they are, for ending them so that they
/// come back under the policies as they are now. A target session does not record its
/// account, so a scope naming one covers every session of its user on the target.
pub async fn sessions_covered_by(
    db: &DatabaseConnection,
    kind: ControlPolicyKind,
    scope: ControlScope,
) -> Result<Vec<(UserSessionId, String)>, DbErr> {
    let targets: HashMap<TargetId, Option<TargetGroupId>> = Target::Entity::find()
        .all(db)
        .await?
        .into_iter()
        .filter(|target| covers_target_kind(kind, &target.kind))
        .map(|target| (target.id, target.group_id))
        .collect();
    let members: Option<HashSet<Uuid>> = match scope.role_id {
        None => None,
        Some(role_id) => Some(
            UserRoleAssignment::Entity::find_active()
                .filter(UserRoleAssignment::Column::RoleId.eq(role_id))
                .all(db)
                .await?
                .into_iter()
                .map(|assignment| assignment.user_id.0)
                .collect(),
        ),
    };
    let open = TargetSession::Entity::find()
        .filter(TargetSession::Column::Ended.is_null())
        .find_also_related(UserSession::Entity)
        .all(db)
        .await?;
    let mut seen = HashSet::new();
    let mut covered = vec![];
    for (target_session, user_session) in open {
        let Some(user_session) = user_session.filter(|session| session.ended.is_none()) else {
            continue;
        };
        let (Some(user_id), Some(group)) = (
            user_session.user_id.map(|id| id.0),
            targets.get(&target_session.target_id),
        ) else {
            continue;
        };
        let matches = scope.user_id.is_none_or(|id| id == user_id)
            && members
                .as_ref()
                .is_none_or(|members| members.contains(&user_id))
            && scope
                .target_id
                .is_none_or(|id| id == target_session.target_id.0)
            && scope
                .target_group_id
                .is_none_or(|id| group.map(|group| group.0) == Some(id));
        if matches && seen.insert(user_session.id) {
            covered.push((user_session.id, user_session.username.unwrap_or_default()));
        }
    }
    Ok(covered)
}

/// The names of the policies that cover targets through one of `groups`.
pub async fn policies_of_target_groups<C: ConnectionTrait>(
    db: &C,
    groups: impl IntoIterator<Item = Uuid>,
) -> Result<Vec<String>, DbErr> {
    let groups = groups.into_iter().collect::<Vec<_>>();
    if groups.is_empty() {
        return Ok(vec![]);
    }
    Ok(ControlPolicy::Entity::find()
        .filter(ControlPolicy::Column::TargetGroupId.is_in(groups))
        .order_by_asc(ControlPolicy::Column::Name)
        .all(db)
        .await?
        .into_iter()
        .map(|policy| policy.name)
        .collect())
}

/// Record that moving `target` out of `previous_group` changed which policies cover it.
/// Nothing is recorded when neither group has any.
pub async fn audit_target_moved<C: ConnectionTrait>(
    db: &C,
    target: &Target::Model,
    previous_group: Option<Uuid>,
    actor: Option<Uuid>,
) {
    let current_group = target.group_id.map(|id| id.0);
    if current_group == previous_group {
        return;
    }
    let lost = policies_of_target_groups(db, previous_group).await;
    let gained = policies_of_target_groups(db, current_group).await;
    match (lost, gained) {
        (Ok(lost), Ok(gained)) if lost.is_empty() && gained.is_empty() => {}
        (Ok(lost), Ok(gained)) => AuditEvent::ControlPolicyTargetMoved {
            target_id: target.id.0,
            target_name: target.name.clone(),
            no_longer_covering: lost.join(", "),
            now_covering: gained.join(", "),
            actor_user_id: actor,
        }
        .emit(),
        // The move is saved either way.
        (Err(error), _) | (_, Err(error)) => {
            warn!(%error, target = %target.name, "Could not check which control policies a target move affects");
        }
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests;

#[cfg(test)]
mod combination_tests {
    use warpgate_common::{SshExecControl, SshExecMode};

    use super::*;

    fn subject() -> ControlSubject {
        ControlSubject {
            user_id: Uuid::new_v4(),
            username: "user".into(),
            target_id: Uuid::new_v4(),
            target_name: "target".into(),
            account_id: None,
            account: None,
            posix_shell: true,
        }
    }

    fn listed(commands: &[&str]) -> SshControlRules {
        SshControlRules {
            exec: SshExecControl {
                mode: SshExecMode::List,
                commands: commands.iter().map(|&c| c.to_owned()).collect(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn a_command_read_by_a_policy_is_forwarded_as_it_was_read() {
        let patterns = SshControlRules {
            exec: SshExecControl {
                mode: SshExecMode::List,
                patterns: vec!["ls **".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let request = SshRequest::Exec("ls   '-l'");
        let enforced = ConnectionControls::new(
            subject(),
            vec![policy(
                "a",
                ControlPolicyMode::Enforce,
                Some(patterns.clone()),
            )],
        );
        assert_eq!(enforced.check(&request), Ok(Some("ls -l".into())));
        let monitored = ConnectionControls::new(
            subject(),
            vec![policy(
                "a",
                ControlPolicyMode::Monitor,
                Some(patterns.clone()),
            )],
        );
        assert_eq!(monitored.check(&request), Ok(None));
        // Not without knowing the target reads it the same way.
        let unknown_shell = ConnectionControls::new(
            ControlSubject {
                posix_shell: false,
                ..subject()
            },
            vec![policy("a", ControlPolicyMode::Enforce, Some(patterns))],
        );
        let refused = unknown_shell.check(&request).expect_err("refused");
        assert!(refused.0.contains("POSIX"), "{refused}");
    }

    #[test]
    fn a_rewritten_command_is_not_one_another_policy_denies() {
        let reads = SshControlRules {
            exec: SshExecControl {
                mode: SshExecMode::List,
                patterns: vec!["reboot".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let denies = SshControlRules {
            exec: SshExecControl {
                mode: SshExecMode::Any,
                denied: vec!["reboot".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let controls = ConnectionControls::new(
            subject(),
            vec![
                policy("a", ControlPolicyMode::Enforce, Some(reads)),
                policy("b", ControlPolicyMode::Enforce, Some(denies)),
            ],
        );
        for command in ["reboot", "'reboot'", "reboot "] {
            let request = SshRequest::Exec(command);
            assert!(controls.check(&request).is_err(), "{command:?}");
            assert_eq!(
                controls.refused_by(&request).map(|p| p.name.as_str()),
                Some("b"),
                "{command:?}"
            );
        }
    }

    #[test]
    fn file_operations_have_to_pass_every_policy() {
        let files = |read_only, paths: &[&str]| SshControlRules {
            sftp: true,
            sftp_read_only: read_only,
            sftp_paths: paths.iter().map(|&p| p.to_owned()).collect(),
            ..Default::default()
        };
        let controls = ConnectionControls::new(
            subject(),
            vec![
                policy(
                    "a",
                    ControlPolicyMode::Enforce,
                    Some(files(false, &["/srv"])),
                ),
                policy("b", ControlPolicyMode::Enforce, Some(files(true, &[]))),
                policy(
                    "c",
                    ControlPolicyMode::Monitor,
                    Some(files(false, &["/tmp"])),
                ),
            ],
        );
        assert!(controls.limits_sftp() && controls.enforces_sftp_limits());
        assert!(controls.limits_sftp_paths());
        let names = |access, path: &str| {
            controls
                .file_refusals(&[(access, Some(path.as_bytes()))])
                .into_iter()
                .map(|(policy, _)| policy.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(SftpAccess::Read, "/srv/x"), ["c"]);
        assert_eq!(names(SftpAccess::Write, "/srv/x"), ["b", "c"]);
        assert_eq!(names(SftpAccess::Read, "/etc/x"), ["a", "c"]);
        // Only the first enforced policy is named.
        assert_eq!(names(SftpAccess::Write, "/etc/x"), ["a", "c"]);

        let unlimited = ConnectionControls::new(
            subject(),
            vec![policy(
                "a",
                ControlPolicyMode::Enforce,
                Some(files(false, &[])),
            )],
        );
        assert!(!unlimited.limits_sftp());
    }

    fn policy(
        name: &str,
        mode: ControlPolicyMode,
        rules: Option<SshControlRules>,
    ) -> AppliedControlPolicy {
        AppliedControlPolicy {
            id: Uuid::new_v4(),
            name: name.into(),
            mode,
            rules,
        }
    }

    fn admits(controls: &ConnectionControls, request: SshRequest<'_>) -> bool {
        controls.admit(Uuid::new_v4(), None, &request).is_ok()
    }

    #[test]
    fn a_connection_no_policy_covers_is_not_restricted() {
        let controls = ConnectionControls::new(subject(), vec![]);
        for request in [
            SshRequest::Shell,
            SshRequest::Exec("anything"),
            SshRequest::Subsystem("anything"),
            SshRequest::Env("LD_PRELOAD"),
            SshRequest::X11,
            SshRequest::AgentForward,
        ] {
            assert!(admits(&controls, request), "{request:?}");
        }
    }

    #[test]
    fn a_console_takes_the_place_of_a_shell_only_when_every_policy_leaves_room() {
        let console = || SshControlRules {
            console: true,
            ..listed(&["id"])
        };
        let shell = || SshControlRules {
            shell: true,
            ..Default::default()
        };
        let offered = |policies: Vec<AppliedControlPolicy>| {
            ConnectionControls::new(subject(), policies).console_instead_of_shell()
        };
        let enforced = |name, rules| policy(name, ControlPolicyMode::Enforce, Some(rules));

        assert!(offered(vec![enforced("a", console())]));
        assert!(offered(vec![
            enforced("a", console()),
            enforced("b", shell())
        ]));
        // Nothing refuses a shell, or something refuses both.
        assert!(!offered(vec![]));
        assert!(!offered(vec![enforced("a", shell())]));
        assert!(!offered(vec![
            enforced("a", console()),
            enforced("b", listed(&["id"]))
        ]));
        // Monitoring changes nothing that runs, either way.
        assert!(!offered(vec![policy(
            "a",
            ControlPolicyMode::Monitor,
            Some(console())
        )]));
        assert!(offered(vec![
            enforced("a", console()),
            policy("b", ControlPolicyMode::Monitor, Some(listed(&["id"])))
        ]));
    }

    #[test]
    fn cd_needs_every_policy_that_refuses_a_shell_to_allow_the_directory() {
        let console = |directories: &[&str]| SshControlRules {
            console: true,
            console_directories: directories.iter().map(|&d| d.to_owned()).collect(),
            ..listed(&["id"])
        };
        let shell = SshControlRules {
            shell: true,
            ..Default::default()
        };
        let controls = ConnectionControls::new(
            subject(),
            vec![
                policy(
                    "a",
                    ControlPolicyMode::Enforce,
                    Some(console(&["/var/log", "/srv"])),
                ),
                policy("b", ControlPolicyMode::Enforce, Some(console(&["/var"]))),
                policy("c", ControlPolicyMode::Enforce, Some(shell)),
                policy("d", ControlPolicyMode::Monitor, Some(console(&[]))),
            ],
        );
        let moves = |controls: &ConnectionControls, directory| {
            controls
                .admit_directory(Uuid::new_v4(), Uuid::new_v4(), directory)
                .is_ok()
        };
        assert!(moves(&controls, None));
        assert!(moves(&controls, Some("/var/log/nginx")));
        assert!(!moves(&controls, Some("/var/lib")));
        assert!(!moves(&controls, Some("/srv")));
        assert_eq!(controls.console_guide().directories, ["/var/log"]);

        // Nothing listed, or a shell that is not known to read `cd` as written.
        let nowhere = ConnectionControls::new(
            subject(),
            vec![policy("a", ControlPolicyMode::Enforce, Some(console(&[])))],
        );
        assert!(!moves(&nowhere, None));
        let unknown_shell = ConnectionControls::new(
            ControlSubject {
                posix_shell: false,
                ..subject()
            },
            vec![policy(
                "a",
                ControlPolicyMode::Enforce,
                Some(console(&["/"])),
            )],
        );
        assert!(!moves(&unknown_shell, None));
        assert!(!moves(&unknown_shell, Some("/var")));
        assert!(unknown_shell.console_guide().directories.is_empty());
    }

    #[test]
    fn the_guide_offers_only_what_would_be_allowed() {
        let rules = |commands: &[&str], pipes| {
            let mut rules = listed(commands);
            rules.console = true;
            rules.exec.pipes = pipes;
            rules
        };
        let controls = ConnectionControls::new(
            subject(),
            vec![
                policy(
                    "a",
                    ControlPolicyMode::Enforce,
                    Some(rules(&["id", "date"], true)),
                ),
                policy(
                    "b",
                    ControlPolicyMode::Enforce,
                    Some(rules(&["id", "uptime"], false)),
                ),
            ],
        );
        let guide = controls.console_guide();
        assert_eq!(guide.commands, ["id"]);
        assert!(!guide.any_command && !guide.pipes && guide.several_policies);
    }

    #[test]
    fn a_command_has_to_be_on_every_list() {
        let controls = ConnectionControls::new(
            subject(),
            vec![
                policy(
                    "a",
                    ControlPolicyMode::Enforce,
                    Some(listed(&["id", "uptime"])),
                ),
                policy(
                    "b",
                    ControlPolicyMode::Enforce,
                    Some(listed(&["id", "date"])),
                ),
            ],
        );
        assert!(admits(&controls, SshRequest::Exec("id")));
        assert!(!admits(&controls, SshRequest::Exec("uptime")));
        assert!(!admits(&controls, SshRequest::Exec("date")));
    }

    #[test]
    fn one_policy_saying_no_is_enough() {
        let controls = ConnectionControls::new(
            subject(),
            vec![
                policy(
                    "allows",
                    ControlPolicyMode::Enforce,
                    Some(SshControlRules {
                        shell: true,
                        ..Default::default()
                    }),
                ),
                policy(
                    "refuses",
                    ControlPolicyMode::Enforce,
                    Some(Default::default()),
                ),
            ],
        );
        let refusal = controls
            .admit(Uuid::new_v4(), None, &SshRequest::Shell)
            .expect_err("refused");
        assert!(refusal.0.contains("\"refuses\""), "{refusal}");
    }

    #[test]
    fn monitoring_never_blocks() {
        let controls = ConnectionControls::new(
            subject(),
            vec![policy(
                "watching",
                ControlPolicyMode::Monitor,
                Some(Default::default()),
            )],
        );
        assert!(admits(&controls, SshRequest::Shell));
        assert_eq!(controls.would_be_refused_by(SshRequest::Shell).count(), 1);
    }

    #[test]
    fn rules_that_cannot_be_read_refuse_when_enforced_and_not_when_monitored() {
        let enforced = ConnectionControls::new(
            subject(),
            vec![policy("broken", ControlPolicyMode::Enforce, None)],
        );
        assert!(!admits(&enforced, SshRequest::Shell));
        assert!(enforced.unreadable().is_some());
        let monitored = ConnectionControls::new(
            subject(),
            vec![policy("broken", ControlPolicyMode::Monitor, None)],
        );
        assert!(admits(&monitored, SshRequest::Shell));
        assert!(monitored.unreadable().is_none());
    }
}
