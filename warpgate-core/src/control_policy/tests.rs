//! Control policies against a migrated in-memory database: which of them cover a connection,
//! and what can be saved. How several combine is tested without a database in the parent
//! module, and what one rule set allows in `warpgate_common`.

use sea_orm::Database;
use serde_json::json;
use warpgate_common::TargetOptions;
use warpgate_db_entities::Parameters::{ConfigMigrationValues, set_config_migration_values};
use warpgate_db_migrations::migrate_database;

use super::*;
use crate::resources::{ResourceError, roles, target_groups};

async fn migrated_db() -> DatabaseConnection {
    set_config_migration_values(ConfigMigrationValues::default());
    let db = Database::connect("sqlite::memory:").await.unwrap();
    migrate_database(&db).await.unwrap();
    db
}

async fn user(db: &DatabaseConnection) -> Uuid {
    let id = Uuid::new_v4();
    User::ActiveModel {
        id: Set(UserId(id)),
        username: Set(format!("user-{id}")),
        description: Set(String::new()),
        credential_policy: Set(json!({})),
        rate_limit_bytes_per_second: Set(None),
        ldap_server_id: Set(None),
        ldap_object_uuid: Set(None),
        allowed_ip_ranges: Set(serde_json::Value::Null),
        provider: Set(None),
    }
    .insert(db)
    .await
    .unwrap();
    id
}

async fn member_of_new_role(db: &DatabaseConnection, user_id: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    Role::ActiveModel {
        id: Set(RoleId(id)),
        name: Set(format!("role-{id}")),
        description: Set(String::new()),
        is_default: Set(false),
        provider: Set(None),
    }
    .insert(db)
    .await
    .unwrap();
    UserRoleAssignment::ActiveModel {
        user_id: Set(UserId(user_id)),
        role_id: Set(RoleId(id)),
        granted_at: Set(None),
        expires_at: Set(None),
        revoked_at: Set(None),
    }
    .insert(db)
    .await
    .unwrap();
    id
}

async fn group(db: &DatabaseConnection) -> Uuid {
    let id = Uuid::new_v4();
    TargetGroup::ActiveModel {
        id: Set(TargetGroupId(id)),
        name: Set(format!("group-{id}")),
        description: Set(String::new()),
        color: Set(None),
        provider: Set(None),
    }
    .insert(db)
    .await
    .unwrap();
    id
}

async fn target(db: &DatabaseConnection, options: serde_json::Value, group: Option<Uuid>) -> Uuid {
    let id = Uuid::new_v4();
    let options: TargetOptions = serde_json::from_value(options).unwrap();
    Target::ActiveModel {
        id: Set(TargetId(id)),
        name: Set(format!("target-{id}")),
        description: Set(String::new()),
        kind: Set(TargetKind::from(&options)),
        options: Set(serde_json::to_value(&options).unwrap()),
        rate_limit_bytes_per_second: Set(None),
        group_id: Set(group.map(TargetGroupId)),
        ticket_max_duration_seconds: Set(None),
        ticket_requests_disabled: Set(false),
        ticket_require_approval: Set(false),
        ticket_max_uses: Set(None),
        require_approval: Set(false),
        provider: Set(None),
    }
    .insert(db)
    .await
    .unwrap();
    id
}

async fn ssh_target(db: &DatabaseConnection, group: Option<Uuid>) -> Uuid {
    target(db, json!({"ssh": {"host": "h"}}), group).await
}

fn data(name: &str, scope: ControlScope) -> ControlPolicyData {
    ControlPolicyData {
        name: name.into(),
        description: String::new(),
        kind: ControlPolicyKind::Ssh,
        mode: ControlPolicyMode::Enforce,
        enabled: true,
        scope,
        ssh: Some(SshControlRules::default()),
        database: None,
    }
}

async fn names(
    db: &DatabaseConnection,
    user_id: Uuid,
    target_id: Uuid,
    account_id: Option<Uuid>,
) -> Vec<String> {
    applicable_policies(db, ControlPolicyKind::Ssh, user_id, target_id, account_id)
        .await
        .unwrap()
        .into_iter()
        .map(|policy| policy.name)
        .collect()
}

#[tokio::test]
async fn every_set_scope_has_to_match() {
    let db = migrated_db().await;
    let (alice, bob) = (user(&db).await, user(&db).await);
    let role = member_of_new_role(&db, alice).await;
    let production = group(&db).await;
    let inside = ssh_target(&db, Some(production)).await;
    let outside = ssh_target(&db, None).await;

    assert!(names(&db, alice, inside, None).await.is_empty());

    for (name, scope) in [
        (
            "alice",
            ControlScope {
                user_id: Some(alice),
                ..Default::default()
            },
        ),
        (
            "role",
            ControlScope {
                role_id: Some(role),
                ..Default::default()
            },
        ),
        (
            "production",
            ControlScope {
                target_group_id: Some(production),
                ..Default::default()
            },
        ),
        (
            "alice-outside",
            ControlScope {
                user_id: Some(alice),
                target_id: Some(outside),
                ..Default::default()
            },
        ),
    ] {
        create_policy(&db, data(name, scope), None).await.unwrap();
    }

    assert_eq!(
        names(&db, alice, inside, None).await,
        ["alice", "production", "role"]
    );
    assert_eq!(
        names(&db, alice, outside, None).await,
        ["alice", "alice-outside", "role"]
    );
    assert_eq!(names(&db, bob, inside, None).await, ["production"]);
    assert!(names(&db, bob, outside, None).await.is_empty());
}

#[tokio::test]
async fn disabled_policies_and_unreadable_rules() {
    let db = migrated_db().await;
    let alice = user(&db).await;
    let target = ssh_target(&db, None).await;
    let scope = ControlScope {
        user_id: Some(alice),
        ..Default::default()
    };
    let mut disabled = data("disabled", scope);
    disabled.enabled = false;
    create_policy(&db, disabled, None).await.unwrap();
    assert!(names(&db, alice, target, None).await.is_empty());

    let broken = create_policy(&db, data("broken", scope), None)
        .await
        .unwrap();
    let mut model: ControlPolicy::ActiveModel = broken.into();
    model.rules = Set(json!({"version": 99}));
    model.mode = Set("something new".into());
    model.update(&db).await.unwrap();

    let subject = ControlSubject {
        user_id: alice,
        username: "alice".into(),
        target_id: target,
        target_name: "target".into(),
        account_id: None,
        account: None,
        posix_shell: true,
    };
    let controls = connection_controls(&db, subject.clone()).await.unwrap();
    assert_eq!(controls.policies().len(), 1);
    assert!(controls.refused_by(&SshRequest::Shell).is_some());
    // And no connection is set up under it.
    let refused = controls_for_connection(&db, subject)
        .await
        .expect_err("refused");
    assert!(refused.0.contains("\"broken\""), "{refused}");
}

#[tokio::test]
async fn an_access_group_with_policies_cannot_be_deleted() {
    let db = migrated_db().await;
    let alice = user(&db).await;
    let role = member_of_new_role(&db, alice).await;
    let target = ssh_target(&db, None).await;
    let policy = create_policy(
        &db,
        data(
            "group",
            ControlScope {
                role_id: Some(role),
                ..Default::default()
            },
        ),
        None,
    )
    .await
    .unwrap();

    let refused = roles::delete(&db, crate::resources::Actor::Admin, RoleId(role)).await;
    assert!(matches!(refused, Err(ResourceError::Invalid(_))));
    // Nothing of the group went: its member is still restricted.
    assert_eq!(names(&db, alice, target, None).await, ["group"]);

    delete_policy(&db, policy.id).await.unwrap();
    assert!(
        roles::delete(&db, crate::resources::Actor::Admin, RoleId(role))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn what_cannot_be_saved() {
    let db = migrated_db().await;
    let alice = user(&db).await;
    let web = target(&db, json!({"http": {"url": "http://h"}}), None).await;
    let ssh = ssh_target(&db, None).await;
    let for_alice = ControlScope {
        user_id: Some(alice),
        ..Default::default()
    };

    let mut database = data("database", for_alice);
    database.kind = ControlPolicyKind::Database;
    let mut no_rules = data("no rules", for_alice);
    no_rules.ssh = None;
    for refused in [
        database,
        no_rules,
        data("", for_alice),
        data("no scope", ControlScope::default()),
        data(
            "not ssh",
            ControlScope {
                target_id: Some(web),
                ..Default::default()
            },
        ),
        data(
            "account without target",
            ControlScope {
                target_account_id: Some(Uuid::new_v4()),
                ..Default::default()
            },
        ),
        data(
            "not its account",
            ControlScope {
                target_id: Some(ssh),
                target_account_id: Some(Uuid::new_v4()),
                ..Default::default()
            },
        ),
        data(
            "no such group",
            ControlScope {
                target_group_id: Some(Uuid::new_v4()),
                ..Default::default()
            },
        ),
    ] {
        let name = refused.name.clone();
        assert!(
            matches!(
                create_policy(&db, refused, None).await,
                Err(ControlPolicyError::Invalid(_))
            ),
            "{name}"
        );
    }

    create_policy(&db, data("Taken", for_alice), None)
        .await
        .unwrap();
    assert!(matches!(
        create_policy(&db, data("taken", for_alice), None).await,
        Err(ControlPolicyError::Conflict(_))
    ));
}

#[tokio::test]
async fn a_target_group_with_policies_cannot_be_deleted() {
    let db = migrated_db().await;
    let production = group(&db).await;
    let policy = create_policy(
        &db,
        data(
            "production",
            ControlScope {
                target_group_id: Some(production),
                ..Default::default()
            },
        ),
        None,
    )
    .await
    .unwrap();

    let refused = target_groups::delete(
        &db,
        crate::resources::Actor::Admin,
        TargetGroupId(production),
    )
    .await;
    assert!(matches!(refused, Err(ResourceError::Invalid(_))));

    delete_policy(&db, policy.id).await.unwrap();
    assert!(
        target_groups::delete(
            &db,
            crate::resources::Actor::Admin,
            TargetGroupId(production)
        )
        .await
        .is_ok()
    );
}
