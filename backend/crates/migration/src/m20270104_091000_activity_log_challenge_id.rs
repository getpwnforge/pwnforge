//! `activity_log.challenge_id`: the challenge a line is about, for the history
//! of one challenge.
//!
//! A line about a note or a file has that note or file as its target, and names
//! the challenge in its payload alone, where no index reaches it. Generated, so
//! that the expression is written once and the lines already there have it too.
//!
//! No foreign key: like `target_id`, it outlives the challenge.
//!
//! A payload whose id does not read as one makes the insert fail. Only
//! `activity_service` writes it, from a `Uuid`, so that is a bug caught when it
//! happens rather than a line missing from a history.
//!
//! Rewrites the table under an exclusive lock: 1 s for 258,000 lines.

use sea_orm_migration::prelude::extension::postgres::PgExpr;
use sea_orm_migration::prelude::*;

#[derive(DeriveIden, Clone, Copy)]
enum ActivityLog {
    Table,
    Id,
    TargetType,
    TargetId,
    Payload,
    CreatedAt,
    ChallengeId,
}

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20270104_091000_activity_log_challenge_id"
    }
}

const INDEX: &str = "idx_activity_log_challenge";

/// The target when it is a challenge, what the payload names when it is a note
/// or a file, and nothing for the rest (a tag, a member).
fn challenge_of_the_line() -> CaseStatement {
    let target = || Expr::col(ActivityLog::TargetType);
    let named = Expr::col(ActivityLog::Payload).cast_json_field("challenge_id");
    CaseStatement::new()
        .case(target().eq("challenge"), Expr::col(ActivityLog::TargetId))
        .case(
            target().is_in(["note", "attachment"]),
            Func::cast_as(named, "uuid"),
        )
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(ActivityLog::Table)
                    .add_column(
                        ColumnDef::new(ActivityLog::ChallengeId)
                            .uuid()
                            .generated(challenge_of_the_line(), true),
                    )
                    .to_owned(),
            )
            .await?;
        // The history of a challenge, newest first, paged by (created_at, id).
        manager
            .create_index(
                Index::create()
                    .name(INDEX)
                    .table(ActivityLog::Table)
                    .col(ActivityLog::ChallengeId)
                    .col((ActivityLog::CreatedAt, IndexOrder::Desc))
                    .col((ActivityLog::Id, IndexOrder::Desc))
                    .and_where(Expr::col(ActivityLog::ChallengeId).is_not_null())
                    .to_owned(),
            )
            .await
    }

    /// Loses nothing: the column comes from the others, and the index goes with
    /// it.
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(ActivityLog::Table)
                    .drop_column(ActivityLog::ChallengeId)
                    .to_owned(),
            )
            .await
    }
}
