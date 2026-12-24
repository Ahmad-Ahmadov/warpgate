//! A command and query control policy: what a connection may *do*, for the users, targets and
//! accounts it covers.
//!
//! The scope is the set of columns that are filled in; a policy applies to a connection only
//! when every one of them matches it. `role_id` is an access group, `target_group_id` a target
//! group. At least one is always set: there is no global policy. See
//! `warpgate_core::control_policy` for how several combine.
//!
//! An access group or a target group with policies cannot be deleted: its members or targets
//! would silently stop being restricted. When a user, target or account is deleted its id
//! matches nothing any more, so the policy covers nothing until it is edited or removed.

use sea_orm::entity::prelude::*;
use serde::Serialize;
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize)]
#[sea_orm(table_name = "control_policies")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(column_type = "String(StringLen::N(256))")]
    pub name: String,
    #[sea_orm(column_type = "Text")]
    pub description: String,
    /// A `warpgate_common::ControlPolicyKind`.
    #[sea_orm(column_type = "String(StringLen::N(16))")]
    pub kind: String,
    /// A `warpgate_common::ControlPolicyMode`.
    #[sea_orm(column_type = "String(StringLen::N(16))")]
    pub mode: String,
    pub enabled: bool,
    pub user_id: Option<Uuid>,
    /// An access group: a role.
    pub role_id: Option<Uuid>,
    pub target_id: Option<Uuid>,
    pub target_account_id: Option<Uuid>,
    pub target_group_id: Option<Uuid>,
    /// The rules of `kind`: a `warpgate_common::SshControlRules`.
    pub rules: serde_json::Value,
    pub created_by: Option<Uuid>,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
