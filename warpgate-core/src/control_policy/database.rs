//! Query control on a database connection. Which policies cover it, how they combine and
//! what fails closed are as for SSH; what they decide on is `warpgate_common::database_rules`.

use sea_orm::{DatabaseConnection, DbErr};
use tracing::error;
use uuid::Uuid;
use warpgate_common::{
    ControlPolicyKind, ControlPolicyMode, DatabaseControlRules, SqlDialect, SqlRefusal,
};
use warpgate_db_entities::ControlPolicy;

use super::{ControlRefusal, ControlSubject, applicable_policies};
use crate::logging::AuditEvent;

/// One policy, as it applies to a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedDatabasePolicy {
    pub id: Uuid,
    pub name: String,
    pub mode: ControlPolicyMode,
    /// `None`: stored rules that cannot be read, which allow nothing.
    pub rules: Option<DatabaseControlRules>,
}

impl From<ControlPolicy::Model> for AppliedDatabasePolicy {
    fn from(policy: ControlPolicy::Model) -> Self {
        Self {
            id: policy.id,
            mode: ControlPolicyMode::from_stored(&policy.mode),
            rules: DatabaseControlRules::from_stored(policy.rules),
            name: policy.name,
        }
    }
}

impl AppliedDatabasePolicy {
    fn decide_sql(&self, sql: &str, dialect: SqlDialect) -> Result<(), SqlRefusal> {
        match &self.rules {
            Some(rules) => rules.check(sql, dialect),
            None => Err(SqlRefusal::Unreadable("the policy cannot be read")),
        }
    }

    fn decide_database(&self, name: &str, dialect: SqlDialect) -> Result<(), SqlRefusal> {
        if self
            .rules
            .as_ref()
            .is_some_and(|rules| rules.allows_selecting(name, dialect))
        {
            Ok(())
        } else {
            Err(SqlRefusal::Database(name.to_owned()))
        }
    }
}

/// The restrictions on one database connection.
#[derive(Clone)]
pub struct DatabaseControls {
    subject: ControlSubject,
    dialect: SqlDialect,
    /// By name, so that the same policy is named every time.
    policies: Vec<AppliedDatabasePolicy>,
}

impl DatabaseControls {
    pub fn new(
        subject: ControlSubject,
        dialect: SqlDialect,
        mut policies: Vec<AppliedDatabasePolicy>,
    ) -> Self {
        policies.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        Self {
            subject,
            dialect,
            policies,
        }
    }

    pub fn policies(&self) -> &[AppliedDatabasePolicy] {
        &self.policies
    }

    /// Whether any policy, enforced or monitored, covers the connection.
    pub fn is_covered(&self) -> bool {
        !self.policies.is_empty()
    }

    fn enforced(&self) -> impl Iterator<Item = &AppliedDatabasePolicy> {
        self.policies
            .iter()
            .filter(|policy| policy.mode == ControlPolicyMode::Enforce)
    }

    /// Whether anything can be refused, so that the connection's settings have to be pinned.
    pub fn is_enforced(&self) -> bool {
        self.enforced().next().is_some()
    }

    /// Whether an enforced policy lets the connection only read.
    pub fn read_only(&self) -> bool {
        self.enforced()
            .any(|policy| policy.rules.as_ref().is_some_and(|rules| rules.read_only))
    }

    /// Whether `policy`, one of this connection's, allows `sql`.
    pub fn allows_sql(&self, policy: &AppliedDatabasePolicy, sql: &str) -> bool {
        policy.decide_sql(sql, self.dialect).is_ok()
    }

    /// Whether the enforced policies allow `sql`, with the reason if not. Records nothing.
    pub fn check_sql(&self, sql: &str) -> Result<(), ControlRefusal> {
        for policy in self.enforced() {
            if let Err(why) = policy.decide_sql(sql, self.dialect) {
                return Err(refusal(policy, "this query", &why));
            }
        }
        Ok(())
    }

    /// Decide a query that is being sent, and record what was refused or would have been.
    pub fn admit_sql(&self, session_id: Uuid, sql: &str) -> Result<(), ControlRefusal> {
        self.admit(session_id, "sql", "this query", |policy| {
            policy.decide_sql(sql, self.dialect)
        })
    }

    /// Decide the use of a database, and record what was refused or would have been.
    pub fn admit_database(&self, session_id: Uuid, name: &str) -> Result<(), ControlRefusal> {
        self.admit(session_id, "database", "this database", |policy| {
            policy.decide_database(name, self.dialect)
        })
    }

    fn admit(
        &self,
        session_id: Uuid,
        request: &str,
        what: &str,
        decide: impl Fn(&AppliedDatabasePolicy) -> Result<(), SqlRefusal>,
    ) -> Result<(), ControlRefusal> {
        let mut refused = Ok(());
        for policy in &self.policies {
            let Err(why) = decide(policy) else {
                continue;
            };
            let enforced = policy.mode == ControlPolicyMode::Enforce;
            // Every monitored policy is recorded, and the first enforced one.
            if enforced && refused.is_err() {
                continue;
            }
            // The reason names things at most; the query itself is never recorded.
            AuditEvent::CommandControlRefused {
                session_id,
                user_id: self.subject.user_id,
                username: self.subject.username.clone(),
                target_id: self.subject.target_id,
                target_name: self.subject.target_name.clone(),
                account: self.subject.account.clone(),
                channel_id: None,
                request: request.to_owned(),
                detail: Some(why.to_string()),
                policy_id: policy.id,
                policy_name: policy.name.clone(),
                enforced,
            }
            .emit();
            if enforced {
                refused = Err(refusal(policy, what, &why));
            }
        }
        refused
    }
}

fn refusal(policy: &AppliedDatabasePolicy, what: &str, why: &SqlRefusal) -> ControlRefusal {
    ControlRefusal(format!(
        "The policy \"{}\" does not allow {what} on this target: {why}. Ask an administrator \
         if you need it.",
        policy.name
    ))
}

/// The restrictions on a database connection, read now. Records nothing.
pub async fn database_controls(
    db: &DatabaseConnection,
    subject: ControlSubject,
    dialect: SqlDialect,
) -> Result<DatabaseControls, DbErr> {
    let policies = applicable_policies(
        db,
        ControlPolicyKind::Database,
        subject.user_id,
        subject.target_id,
        subject.account_id,
    )
    .await?
    .into_iter()
    .map(AppliedDatabasePolicy::from)
    .collect();
    Ok(DatabaseControls::new(subject, dialect, policies))
}

/// The restrictions on a database connection that is about to be set up, or why it must not
/// be. A refusal is audited.
pub async fn database_controls_for_connection(
    db: &DatabaseConnection,
    subject: ControlSubject,
    dialect: SqlDialect,
) -> Result<DatabaseControls, ControlRefusal> {
    let refused = |policy: Option<&AppliedDatabasePolicy>| {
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
    };
    let controls = match database_controls(db, subject.clone(), dialect).await {
        Ok(controls) => controls,
        Err(error) => {
            error!(user = %subject.username, target = %subject.target_name, %error, "Could not load the query control policies, not connecting");
            refused(None);
            return Err(ControlRefusal(
                "Warpgate could not load the query control policies, so it did not connect. Try \
                 again, or ask an administrator to check the server log."
                    .into(),
            ));
        }
    };
    if let Some(policy) = controls.enforced().find(|policy| policy.rules.is_none()) {
        refused(Some(policy));
        return Err(ControlRefusal(format!(
            "Warpgate cannot read the rules of the policy \"{}\", so it did not connect. Ask an \
             administrator to save that policy again.",
            policy.name
        )));
    }
    Ok(controls)
}
