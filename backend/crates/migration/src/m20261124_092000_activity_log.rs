//! `activity_log`: the feed of a workspace, what its members did, as every
//! member of the workspace (guests and viewers included) will read it.
//!
//! What it never holds follows from who reads it:
//! - no flag and no part of one. `challenge.updated` carries the names of the
//!   fields that changed, never their values, so `"flag"` may appear as a
//!   name and never as content. The payload is built from a typed Rust enum;
//!   `ck_activity_log_no_flag` is a tripwire, not the guarantee;
//! - no IP address. Who revealed a flag, from where, is an audit record with
//!   a bounded retention, not a feed item: it gets a table of its own with
//!   the flag encryption lot.
//!
//! `workspace_invitations` stays the record of an invitation's life
//! (pending, accepted, purged after 90 days). The feed only gets
//! `member.joined`, written in the transaction that accepts, and its payload
//! names no invitation: the id would point at nothing once that row is
//! purged.

use sea_orm_migration::prelude::*;

#[derive(DeriveIden)]
enum Users {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Workspaces {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum ActivityLog {
    Table,
    Id,
    WorkspaceId,
    ActorId,
    Type,
    TargetType,
    TargetId,
    Payload,
    CreatedAt,
}

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261124_092000_activity_log"
    }
}

/// Every event of Phase 4. A closed list: each new type means replacing this
/// check, so the whole phase is listed at once. `member.joined` is written by
/// a later lot, with the acceptance of an invitation.
const TYPES: [&str; 11] = [
    "challenge.created",
    "challenge.updated",
    "challenge.status_changed",
    "challenge.solved",
    "challenge.unsolved",
    "challenge.assigned",
    "challenge.unassigned",
    "challenge.deleted",
    "note.added",
    "attachment.added",
    "member.joined",
];
const TARGET_TYPES: [&str; 4] = ["challenge", "note", "attachment", "member"];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(ActivityLog::Table)
                    .col(
                        ColumnDef::new(ActivityLog::Id)
                            .uuid()
                            .not_null()
                            .default(Expr::cust("uuidv7()"))
                            .primary_key(),
                    )
                    .col(ColumnDef::new(ActivityLog::WorkspaceId).uuid().not_null())
                    .col(ColumnDef::new(ActivityLog::ActorId).uuid())
                    .col(ColumnDef::new(ActivityLog::Type).text().not_null())
                    .col(ColumnDef::new(ActivityLog::TargetType).text().not_null())
                    // Polymorphic, so no foreign key: the target may be gone,
                    // and a deleted challenge keeps its line in the feed.
                    .col(ColumnDef::new(ActivityLog::TargetId).uuid())
                    .col(
                        ColumnDef::new(ActivityLog::Payload)
                            .json_binary()
                            .not_null()
                            .default("{}"),
                    )
                    .col(
                        ColumnDef::new(ActivityLog::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null()
                            .default(Expr::cust("now()")),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_activity_log_workspace_id")
                            .from(ActivityLog::Table, ActivityLog::WorkspaceId)
                            .to(Workspaces::Table, Workspaces::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    // SET NULL: the line stays when its author's account goes.
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_activity_log_actor_id")
                            .from(ActivityLog::Table, ActivityLog::ActorId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .check(Check::named(
                        "ck_activity_log_type",
                        Expr::col(ActivityLog::Type).is_in(TYPES),
                    ))
                    .check(Check::named(
                        "ck_activity_log_target_type",
                        Expr::col(ActivityLog::TargetType).is_in(TARGET_TYPES),
                    ))
                    // `note.added` targets a note, `member.joined` a member.
                    .check(Check::named(
                        "ck_activity_log_type_matches_target",
                        Expr::expr(
                            Func::cust("split_part")
                                .arg(Expr::col(ActivityLog::Type))
                                .arg(".")
                                .arg(1),
                        )
                        .eq(Expr::col(ActivityLog::TargetType)),
                    ))
                    .check(Check::named(
                        "ck_activity_log_payload_object",
                        Expr::expr(Func::cust("jsonb_typeof").arg(Expr::col(ActivityLog::Payload)))
                            .eq("object"),
                    ))
                    // Top-level keys only, like the tripwire it is. Written as
                    // SQL because sea-query has no `?|` operator; the text is
                    // a constant.
                    .check(Check::named(
                        "ck_activity_log_no_flag",
                        Expr::cust(
                            r#"NOT ("payload" ?| ARRAY['flag', 'flag_encrypted', 'flag_plaintext'])"#,
                        ),
                    ))
                    .to_owned(),
            )
            .await?;

        // The feed of a workspace, newest first, paged by (created_at, id).
        manager
            .create_index(
                Index::create()
                    .name("idx_activity_log_feed")
                    .table(ActivityLog::Table)
                    .col(ActivityLog::WorkspaceId)
                    .col((ActivityLog::CreatedAt, IndexOrder::Desc))
                    .col((ActivityLog::Id, IndexOrder::Desc))
                    .to_owned(),
            )
            .await?;
        // The history tab of a challenge.
        manager
            .create_index(
                Index::create()
                    .name("idx_activity_log_target")
                    .table(ActivityLog::Table)
                    .col(ActivityLog::TargetType)
                    .col(ActivityLog::TargetId)
                    .col((ActivityLog::CreatedAt, IndexOrder::Desc))
                    .and_where(Expr::col(ActivityLog::TargetId).is_not_null())
                    .to_owned(),
            )
            .await?;
        // What SET NULL scans when an account is deleted.
        manager
            .create_index(
                Index::create()
                    .name("idx_activity_log_actor_id")
                    .table(ActivityLog::Table)
                    .col(ActivityLog::ActorId)
                    .and_where(Expr::col(ActivityLog::ActorId).is_not_null())
                    .to_owned(),
            )
            .await
    }

    /// The indexes go with the table. So does the history, which nothing else
    /// records: rolling back loses the feed.
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(ActivityLog::Table).to_owned())
            .await
    }
}
