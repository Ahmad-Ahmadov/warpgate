//! Command and query control policies (`/control-policies`, needs `AccessRolesAssign`): what a
//! connection may do once it is open. See `warpgate_core::control_policy` for which policies
//! cover a connection and how several combine.
//!
//! `/control-policies/evaluate` answers what one request would get, without making it and
//! without running anything. The server enforces the policies on the connection itself;
//! nothing here is trusted by it. Every change is audited.

use std::collections::HashMap;

use poem_openapi::param::{Path, Query};
use poem_openapi::payload::Json;
use poem_openapi::{ApiResponse, Object, OpenApi};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use time::OffsetDateTime;
use uuid::Uuid;
use warpgate_common::{
    AdminPermission, ControlPolicyKind, ControlPolicyMode, DatabaseControlRules, SqlDialect,
    SshControlRules, SshRequest, SshRequestKind, TargetId, TargetOptions, UserId, WarpgateError,
};
use warpgate_core::SessionsFilter;
use warpgate_core::control_policy::{
    self, ControlPolicyData, ControlPolicyError, ControlScope, ControlSubject,
};
use warpgate_core::logging::AuditEvent;
use warpgate_db_entities::Target::TargetKind;
use warpgate_db_entities::{ControlPolicy, Role, Target, TargetAccount, TargetGroup, User};

use super::AdminContext;

// ---------------------------------------------------------------------------------------
// Presentation
// ---------------------------------------------------------------------------------------

/// A command control policy, with the names of what it covers.
#[derive(Object)]
#[oai(rename = "ControlPolicy")]
struct ControlPolicyView {
    id: Uuid,
    name: String,
    description: String,
    kind: ControlPolicyKind,
    mode: ControlPolicyMode,
    enabled: bool,
    user_id: Option<Uuid>,
    user_name: Option<String>,
    /// An access group.
    role_id: Option<Uuid>,
    role_name: Option<String>,
    target_id: Option<Uuid>,
    target_name: Option<String>,
    target_account_id: Option<Uuid>,
    account: Option<String>,
    target_group_id: Option<Uuid>,
    target_group_name: Option<String>,
    // Absent if the stored rules cannot be read, and then nothing is allowed. (A doc comment
    // here would give generated clients a second copy of the type.)
    ssh: Option<SshControlRules>,
    database: Option<DatabaseControlRules>,
    /// The rules in words, without command lines.
    summary: String,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

#[derive(Object)]
#[oai(rename = "ControlPolicyDataRequest")]
struct ControlPolicyDataRequest {
    name: String,
    #[oai(default)]
    description: String,
    #[oai(default = "default_kind")]
    kind: ControlPolicyKind,
    #[oai(default)]
    mode: ControlPolicyMode,
    #[oai(default = "default_true")]
    enabled: bool,
    /// Cover one user.
    user_id: Option<Uuid>,
    /// Cover the members of an access group.
    role_id: Option<Uuid>,
    /// Cover one target of the policy's kind.
    target_id: Option<Uuid>,
    /// Cover one account on the target (needs `target_id`).
    target_account_id: Option<Uuid>,
    /// Cover the targets in a target group.
    target_group_id: Option<Uuid>,
    // The rules of the `ssh` kind.
    ssh: Option<SshControlRules>,
    // The rules of the `database` kind.
    database: Option<DatabaseControlRules>,
}

#[derive(Object)]
#[oai(rename = "SqlEvaluationRequest")]
struct SqlEvaluationRequest {
    user_id: Uuid,
    target_id: Uuid,
    /// Needed when the target has more than one account.
    target_account_id: Option<Uuid>,
    /// The query to ask about. It is not sent anywhere and not recorded.
    sql: String,
}

const fn default_kind() -> ControlPolicyKind {
    ControlPolicyKind::Ssh
}

const fn default_true() -> bool {
    true
}

#[derive(Object)]
#[oai(rename = "ControlEvaluationRequest")]
struct ControlEvaluationRequest {
    user_id: Uuid,
    target_id: Uuid,
    /// Needed when the target has more than one account.
    target_account_id: Option<Uuid>,
    request: SshRequestKind,
    /// The command, the subsystem or variable name, or the destination.
    value: Option<String>,
}

/// One policy covering the connection, and what it says about the request.
#[derive(Object)]
#[oai(rename = "ControlEvaluationPolicy")]
struct ControlEvaluationPolicy {
    id: Uuid,
    name: String,
    mode: ControlPolicyMode,
    allows: bool,
    /// `false`: the stored rules cannot be read, so the policy allows nothing.
    readable: bool,
}

#[derive(Object)]
#[oai(rename = "ControlEvaluation")]
struct ControlEvaluation {
    /// Whether command control lets the request through. It does not say whether the user
    /// may connect at all: that is Access Control.
    allowed: bool,
    /// What the user would be told.
    message: Option<String>,
    /// Every enabled policy that covers the connection.
    policies: Vec<ControlEvaluationPolicy>,
}

#[derive(ApiResponse)]
enum ListControlPoliciesResponse {
    #[oai(status = 200)]
    Ok(Json<Vec<ControlPolicyView>>),
}

#[allow(clippy::large_enum_variant)]
#[derive(ApiResponse)]
enum SaveControlPolicyResponse {
    #[oai(status = 200)]
    Ok(Json<ControlPolicyView>),
    #[oai(status = 400)]
    BadRequest(Json<String>),
    #[oai(status = 404)]
    NotFound(Json<String>),
    #[oai(status = 409)]
    Conflict(Json<String>),
}

#[derive(ApiResponse)]
enum DeleteControlPolicyResponse {
    #[oai(status = 204)]
    Deleted,
    #[oai(status = 400)]
    BadRequest(Json<String>),
    #[oai(status = 404)]
    NotFound,
}

#[derive(ApiResponse)]
enum EvaluateControlPoliciesResponse {
    #[oai(status = 200)]
    Ok(Json<ControlEvaluation>),
    #[oai(status = 400)]
    BadRequest(Json<String>),
}

/// The open sessions a policy covers, and what was done about them.
#[derive(Object)]
#[oai(rename = "ControlPolicySessions")]
struct ControlPolicySessions {
    sessions: u64,
    /// Whose they are.
    users: Vec<String>,
    /// `false` for a dry run.
    ended: bool,
}

#[derive(ApiResponse)]
enum EndControlPolicySessionsResponse {
    #[oai(status = 200)]
    Ok(Json<ControlPolicySessions>),
    #[oai(status = 404)]
    NotFound,
}

struct Names {
    users: HashMap<Uuid, String>,
    roles: HashMap<Uuid, String>,
    targets: HashMap<Uuid, String>,
    accounts: HashMap<Uuid, String>,
    groups: HashMap<Uuid, String>,
}

impl Names {
    async fn load(db: &DatabaseConnection) -> Result<Self, WarpgateError> {
        Ok(Self {
            users: User::Entity::find()
                .all(db)
                .await?
                .into_iter()
                .map(|user| (user.id.0, user.username))
                .collect(),
            roles: Role::Entity::find()
                .all(db)
                .await?
                .into_iter()
                .map(|role| (role.id.0, role.name))
                .collect(),
            targets: Target::Entity::find()
                .all(db)
                .await?
                .into_iter()
                .map(|target| (target.id.0, target.name))
                .collect(),
            accounts: TargetAccount::Entity::find()
                .all(db)
                .await?
                .into_iter()
                .map(|account| (account.id, account.display_name()))
                .collect(),
            groups: TargetGroup::Entity::find()
                .all(db)
                .await?
                .into_iter()
                .map(|group| (group.id.0, group.name))
                .collect(),
        })
    }
}

/// The name for an id a policy holds; empty if it has been deleted.
fn name_of(names: &HashMap<Uuid, String>, id: Option<Uuid>) -> Option<String> {
    id.map(|id| names.get(&id).cloned().unwrap_or_default())
}

fn present(names: &Names, policy: ControlPolicy::Model) -> ControlPolicyView {
    let kind = ControlPolicyKind::from_stored(&policy.kind);
    let (ssh, database, summary) = rules_of(kind, policy.rules);
    ControlPolicyView {
        id: policy.id,
        name: policy.name,
        description: policy.description,
        kind,
        mode: ControlPolicyMode::from_stored(&policy.mode),
        enabled: policy.enabled,
        user_id: policy.user_id,
        user_name: name_of(&names.users, policy.user_id),
        role_id: policy.role_id,
        role_name: name_of(&names.roles, policy.role_id),
        target_id: policy.target_id,
        target_name: name_of(&names.targets, policy.target_id),
        target_account_id: policy.target_account_id,
        account: name_of(&names.accounts, policy.target_account_id),
        target_group_id: policy.target_group_id,
        target_group_name: name_of(&names.groups, policy.target_group_id),
        summary: summary
            .unwrap_or_else(|| "The rules cannot be read. Save the policy again.".to_owned()),
        ssh,
        database,
        created_at: policy.created_at,
        updated_at: policy.updated_at,
    }
}

/// Stored rules of `kind`, and what they say in words; nothing if they cannot be read.
fn rules_of(
    kind: ControlPolicyKind,
    stored: serde_json::Value,
) -> (
    Option<SshControlRules>,
    Option<DatabaseControlRules>,
    Option<String>,
) {
    match kind {
        ControlPolicyKind::Ssh => {
            let rules = SshControlRules::from_stored(stored);
            let summary = rules.as_ref().map(SshControlRules::describe);
            (rules, None, summary)
        }
        ControlPolicyKind::Database => {
            let rules = DatabaseControlRules::from_stored(stored);
            let summary = rules.as_ref().map(DatabaseControlRules::describe);
            (None, rules, summary)
        }
    }
}

/// Audit a policy change; never carries a command line.
async fn audit_changed(
    db: &DatabaseConnection,
    action: &str,
    policy: &ControlPolicy::Model,
    actor: Option<Uuid>,
) {
    AuditEvent::ControlPolicyChanged {
        action: action.to_owned(),
        policy_id: policy.id,
        policy_name: policy.name.clone(),
        kind: policy.kind.clone(),
        mode: policy.mode.clone(),
        scope: control_policy::describe_scope(db, control_policy::scope_of(policy)).await,
        enabled: policy.enabled,
        rules: rules_of(
            ControlPolicyKind::from_stored(&policy.kind),
            policy.rules.clone(),
        )
        .2
        .unwrap_or_else(|| "unreadable".to_owned()),
        actor_user_id: actor,
    }
    .emit();
}

fn failure(error: ControlPolicyError) -> Result<SaveControlPolicyResponse, WarpgateError> {
    match error {
        ControlPolicyError::Invalid(message) => {
            Ok(SaveControlPolicyResponse::BadRequest(Json(message)))
        }
        ControlPolicyError::NotFound => Ok(SaveControlPolicyResponse::NotFound(Json(
            "Policy not found".into(),
        ))),
        ControlPolicyError::Conflict(message) => {
            Ok(SaveControlPolicyResponse::Conflict(Json(message)))
        }
        ControlPolicyError::Database(error) => Err(error.into()),
    }
}

fn data_of(body: ControlPolicyDataRequest) -> ControlPolicyData {
    ControlPolicyData {
        name: body.name,
        description: body.description,
        kind: body.kind,
        mode: body.mode,
        enabled: body.enabled,
        scope: ControlScope {
            user_id: body.user_id,
            role_id: body.role_id,
            target_id: body.target_id,
            target_account_id: body.target_account_id,
            target_group_id: body.target_group_id,
        },
        ssh: body.ssh,
        database: body.database,
    }
}

/// Whose connection a dry run is about, or what is wrong with the question.
async fn evaluation_subject(
    db: &DatabaseConnection,
    kind: ControlPolicyKind,
    user_id: Uuid,
    target_id: Uuid,
    target_account_id: Option<Uuid>,
) -> Result<Result<(ControlSubject, TargetKind), &'static str>, WarpgateError> {
    let Some(user) = User::Entity::find_by_id(UserId(user_id)).one(db).await? else {
        return Ok(Err("The user does not exist."));
    };
    let Some(target) = Target::Entity::find_by_id(TargetId(target_id))
        .one(db)
        .await?
    else {
        return Ok(Err("The target does not exist."));
    };
    if !control_policy::covers_target_kind(kind, &target.kind) {
        return Ok(Err(match kind {
            ControlPolicyKind::Ssh => "Command control covers SSH targets. Choose an SSH target.",
            ControlPolicyKind::Database => "Choose a PostgreSQL or MySQL target.",
        }));
    }
    let accounts = TargetAccount::Entity::find()
        .filter(TargetAccount::Column::TargetId.eq(target_id))
        .all(db)
        .await?;
    let account = if let Some(id) = target_account_id {
        match accounts.iter().find(|account| account.id == id) {
            Some(account) => Some(account),
            None => return Ok(Err("The account is not one of the target's.")),
        }
    } else {
        let mut usable = accounts.iter().filter(|account| account.enabled);
        let only = usable.next();
        if usable.next().is_some() {
            return Ok(Err(
                "The target has several accounts. Give target_account_id.",
            ));
        }
        only
    };
    let posix_shell = serde_json::from_value::<TargetOptions>(target.options.clone())
        .is_ok_and(|options| matches!(options, TargetOptions::Ssh(ssh) if ssh.posix_shell));
    Ok(Ok((
        ControlSubject {
            user_id,
            username: user.username,
            target_id,
            target_name: target.name,
            account_id: account.map(|account| account.id),
            account: account.map(|account| account.display_name()),
            posix_shell,
        },
        target.kind,
    )))
}

// ---------------------------------------------------------------------------------------
// The API
// ---------------------------------------------------------------------------------------

pub struct ControlPoliciesApi;

#[OpenApi]
impl ControlPoliciesApi {
    /// Every command control policy.
    #[oai(
        path = "/control-policies",
        method = "get",
        operation_id = "list_control_policies"
    )]
    async fn api_list(
        &self,
        admin: AdminContext,
    ) -> Result<ListControlPoliciesResponse, WarpgateError> {
        admin.require(AdminPermission::AccessRolesAssign)?;
        let db = &admin.services().db;
        let names = Names::load(db).await?;
        let policies = control_policy::list_policies(db).await?;
        Ok(ListControlPoliciesResponse::Ok(Json(
            policies
                .into_iter()
                .map(|policy| present(&names, policy))
                .collect(),
        )))
    }

    /// Create a policy. It applies to connections made from now on; sessions already open
    /// keep what they had.
    #[oai(
        path = "/control-policies",
        method = "post",
        operation_id = "create_control_policy"
    )]
    async fn api_create(
        &self,
        admin: AdminContext,
        body: Json<ControlPolicyDataRequest>,
    ) -> Result<SaveControlPolicyResponse, WarpgateError> {
        admin.require(AdminPermission::AccessRolesAssign)?;
        let db = &admin.services().db;
        let actor = Some(admin.auth.user_id().0);
        let created = match control_policy::create_policy(db, data_of(body.0), actor).await {
            Ok(created) => created,
            Err(error) => return failure(error),
        };
        audit_changed(db, "created", &created, actor).await;
        let names = Names::load(db).await?;
        Ok(SaveControlPolicyResponse::Ok(Json(present(
            &names, created,
        ))))
    }

    /// Change a policy.
    #[oai(
        path = "/control-policies/:id",
        method = "put",
        operation_id = "update_control_policy"
    )]
    async fn api_update(
        &self,
        admin: AdminContext,
        id: Path<Uuid>,
        body: Json<ControlPolicyDataRequest>,
    ) -> Result<SaveControlPolicyResponse, WarpgateError> {
        admin.require(AdminPermission::AccessRolesAssign)?;
        let db = &admin.services().db;
        let updated = match control_policy::update_policy(db, id.0, data_of(body.0)).await {
            Ok(updated) => updated,
            Err(error) => return failure(error),
        };
        audit_changed(db, "updated", &updated, Some(admin.auth.user_id().0)).await;
        let names = Names::load(db).await?;
        Ok(SaveControlPolicyResponse::Ok(Json(present(
            &names, updated,
        ))))
    }

    /// Delete a policy.
    #[oai(
        path = "/control-policies/:id",
        method = "delete",
        operation_id = "delete_control_policy"
    )]
    async fn api_delete(
        &self,
        admin: AdminContext,
        id: Path<Uuid>,
    ) -> Result<DeleteControlPolicyResponse, WarpgateError> {
        admin.require(AdminPermission::AccessRolesAssign)?;
        let db = &admin.services().db;
        match control_policy::delete_policy(db, id.0).await {
            Ok(deleted) => {
                audit_changed(db, "deleted", &deleted, Some(admin.auth.user_id().0)).await;
                Ok(DeleteControlPolicyResponse::Deleted)
            }
            Err(ControlPolicyError::NotFound) => Ok(DeleteControlPolicyResponse::NotFound),
            Err(ControlPolicyError::Invalid(message) | ControlPolicyError::Conflict(message)) => {
                Ok(DeleteControlPolicyResponse::BadRequest(Json(message)))
            }
            Err(ControlPolicyError::Database(error)) => Err(error.into()),
        }
    }

    /// End the open SSH sessions a policy covers, so that they come back under the
    /// policies as they are now: a change does not reach a session that is already open.
    /// With `dry_run`, only say whose they are.
    #[oai(
        path = "/control-policies/:id/end-sessions",
        method = "post",
        operation_id = "end_control_policy_sessions"
    )]
    async fn api_end_sessions(
        &self,
        admin: AdminContext,
        id: Path<Uuid>,
        dry_run: Query<Option<bool>>,
    ) -> Result<EndControlPolicySessionsResponse, WarpgateError> {
        admin.require(AdminPermission::SessionsTerminate)?;
        let services = admin.services();
        let db = &services.db;
        let Some(policy) = control_policy::find_policy(db, id.0).await? else {
            return Ok(EndControlPolicySessionsResponse::NotFound);
        };
        let covered = control_policy::sessions_covered_by(
            db,
            ControlPolicyKind::from_stored(&policy.kind),
            control_policy::scope_of(&policy),
        )
        .await?;
        let ended = !dry_run.0.unwrap_or(false);
        let (ids, mut users): (Vec<_>, Vec<_>) = covered.into_iter().unzip();
        let sessions = ids.len() as u64;
        users.sort();
        users.dedup();
        if ended && !ids.is_empty() {
            services
                .close_sessions(SessionsFilter::Sessions { ids })
                .await?;
            AuditEvent::ControlPolicySessionsEnded {
                policy_id: policy.id,
                policy_name: policy.name,
                sessions,
                users: users.join(", "),
                actor_user_id: admin.auth.user_id().0,
            }
            .emit();
        }
        Ok(EndControlPolicySessionsResponse::Ok(Json(
            ControlPolicySessions {
                sessions,
                users,
                ended,
            },
        )))
    }

    /// Ask what one request on one connection would get. Nothing is connected to, run or
    /// recorded.
    #[oai(
        path = "/control-policies/evaluate",
        method = "post",
        operation_id = "evaluate_control_policies"
    )]
    async fn api_evaluate(
        &self,
        admin: AdminContext,
        body: Json<ControlEvaluationRequest>,
    ) -> Result<EvaluateControlPoliciesResponse, WarpgateError> {
        admin.require(AdminPermission::AccessRolesAssign)?;
        let db = &admin.services().db;
        let subject = match evaluation_subject(
            db,
            ControlPolicyKind::Ssh,
            body.user_id,
            body.target_id,
            body.target_account_id,
        )
        .await?
        {
            Ok((subject, _)) => subject,
            Err(message) => {
                return Ok(EvaluateControlPoliciesResponse::BadRequest(Json(
                    message.into(),
                )));
            }
        };
        let request = match SshRequest::from_parts(body.request, body.value.as_deref()) {
            Ok(request) => request,
            Err(message) => {
                return Ok(EvaluateControlPoliciesResponse::BadRequest(Json(
                    message.into(),
                )));
            }
        };
        let controls = control_policy::connection_controls(db, subject).await?;
        // A shell that is refused may still be answered, with the restricted console.
        let console = matches!(request, SshRequest::Shell) && controls.console_instead_of_shell();
        let message = if console {
            Some("No shell: the restricted console is offered instead.".into())
        } else {
            controls.check(&request).err().map(|refusal| refusal.0)
        };
        Ok(EvaluateControlPoliciesResponse::Ok(Json(
            ControlEvaluation {
                allowed: console || message.is_none(),
                message,
                policies: controls
                    .policies()
                    .iter()
                    .map(|policy| ControlEvaluationPolicy {
                        id: policy.id,
                        name: policy.name.clone(),
                        mode: policy.mode,
                        allows: controls.allows(policy, &request),
                        readable: policy.rules.is_some(),
                    })
                    .collect(),
            },
        )))
    }

    /// Ask what one query on one database connection would get. Nothing is connected to, run
    /// or recorded.
    #[oai(
        path = "/control-policies/evaluate-sql",
        method = "post",
        operation_id = "evaluate_sql_control_policies"
    )]
    async fn api_evaluate_sql(
        &self,
        admin: AdminContext,
        body: Json<SqlEvaluationRequest>,
    ) -> Result<EvaluateControlPoliciesResponse, WarpgateError> {
        admin.require(AdminPermission::AccessRolesAssign)?;
        let db = &admin.services().db;
        let (subject, target_kind) = match evaluation_subject(
            db,
            ControlPolicyKind::Database,
            body.user_id,
            body.target_id,
            body.target_account_id,
        )
        .await?
        {
            Ok(found) => found,
            Err(message) => {
                return Ok(EvaluateControlPoliciesResponse::BadRequest(Json(
                    message.into(),
                )));
            }
        };
        let dialect = if target_kind == TargetKind::MySql {
            SqlDialect::MySql
        } else {
            SqlDialect::Postgres
        };
        let controls = control_policy::database_controls(db, subject, dialect).await?;
        let message = controls.check_sql(&body.sql).err().map(|refusal| refusal.0);
        Ok(EvaluateControlPoliciesResponse::Ok(Json(
            ControlEvaluation {
                allowed: message.is_none(),
                message,
                policies: controls
                    .policies()
                    .iter()
                    .map(|policy| ControlEvaluationPolicy {
                        id: policy.id,
                        name: policy.name.clone(),
                        mode: policy.mode,
                        allows: controls.allows_sql(policy, &body.sql),
                        readable: policy.rules.is_some(),
                    })
                    .collect(),
            },
        )))
    }
}
