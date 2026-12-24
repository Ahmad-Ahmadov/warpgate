//! Command and query control: what connections may do, beyond whether they may start.
//!
//! One new table and nothing altered. `control_policies` holds who and what a set of rules
//! covers, and the rules as JSON. A connection that no policy covers behaves exactly as before.
//!
//! `down` drops the table: every connection is unrestricted again.

use sea_orm::Schema;
use sea_orm_migration::prelude::*;

pub mod control_policy {
    use sea_orm::entity::prelude::*;
    use time::OffsetDateTime;
    use uuid::Uuid;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "control_policies")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: Uuid,
        #[sea_orm(column_type = "String(StringLen::N(256))")]
        pub name: String,
        #[sea_orm(column_type = "Text")]
        pub description: String,
        #[sea_orm(column_type = "String(StringLen::N(16))")]
        pub kind: String,
        #[sea_orm(column_type = "String(StringLen::N(16))")]
        pub mode: String,
        pub enabled: bool,
        pub user_id: Option<Uuid>,
        pub role_id: Option<Uuid>,
        pub target_id: Option<Uuid>,
        pub target_account_id: Option<Uuid>,
        pub target_group_id: Option<Uuid>,
        pub rules: serde_json::Value,
        pub created_by: Option<Uuid>,
        pub created_at: OffsetDateTime,
        pub updated_at: OffsetDateTime,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let schema = Schema::new(manager.get_database_backend());
        manager
            .create_table(schema.create_table_from_entity(control_policy::Entity))
            .await?;
        for (name, column) in [
            ("idx_control_policies_user", control_policy::Column::UserId),
            (
                "idx_control_policies_target",
                control_policy::Column::TargetId,
            ),
        ] {
            manager
                .create_index(
                    Index::create()
                        .name(name)
                        .table(control_policy::Entity)
                        .col(column)
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(control_policy::Entity).to_owned())
            .await
    }
}
