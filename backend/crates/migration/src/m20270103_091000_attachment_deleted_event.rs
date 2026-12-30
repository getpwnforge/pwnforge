//! `attachment.deleted` in the feed: an Admin may delete someone else's file,
//! which must leave a trace.
//!
//! Only `ck_activity_log_type` changes. The target `attachment` is there since
//! `attachment.added`, and `ck_activity_log_type_matches_target` compares the
//! start of the type with the target.
//!
//! What the former check admitted, the new one does too, so `up()` cannot fail
//! on a row; `down()` can, and refuses first (see there).

use sea_orm_migration::prelude::*;

#[derive(DeriveIden, Clone, Copy)]
enum ActivityLog {
    Table,
    Type,
}

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20270103_091000_attachment_deleted_event"
    }
}

// Frozen here rather than imported, like every closed set of a migration.
const FORMER_TYPES: [&str; 15] = [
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
    "tag.created",
    "tag.renamed",
    "tag.deleted",
    "note.deleted",
];
const ATTACHMENT_DELETED: &str = "attachment.deleted";

const CK_TYPE: &str = "ck_activity_log_type";

/// Drops the check. The statement locks the table until the end of the
/// migration's transaction, so nothing is written between the drop and the
/// check that takes its place.
async fn drop_check(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    manager
        .alter_table(
            Table::alter()
                .table(ActivityLog::Table)
                .drop_constraint(CK_TYPE)
                .to_owned(),
        )
        .await
}

/// Renders the check through sea-query, which quotes the values itself.
/// `TableAlterStatement` has no "add check" option, so the statement around
/// the expression is the only SQL written by hand, and it is constant.
async fn add_check(
    manager: &SchemaManager<'_>,
    types: impl IntoIterator<Item = &'static str>,
) -> Result<(), DbErr> {
    let mut condition = String::new();
    PostgresQueryBuilder.prepare_expr(&Expr::col(ActivityLog::Type).is_in(types), &mut condition);

    manager
        .get_connection()
        .execute_unprepared(&format!(
            r#"ALTER TABLE "activity_log" ADD CONSTRAINT "{CK_TYPE}" CHECK ({condition})"#
        ))
        .await?;
    Ok(())
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_check(manager).await?;
        add_check(
            manager,
            FORMER_TYPES.into_iter().chain([ATTACHMENT_DELETED]),
        )
        .await
    }

    /// Refuses while the feed holds a deletion: the former schema has no place
    /// for it, and losing the only trace of one is not this migration's to
    /// choose. Counted once the table is locked.
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_check(manager).await?;

        let lines = manager
            .get_connection()
            .query_one(
                Query::select()
                    .expr(Expr::col(Asterisk).count())
                    .from(ActivityLog::Table)
                    .and_where(Expr::col(ActivityLog::Type).eq(ATTACHMENT_DELETED)),
            )
            .await?
            .ok_or_else(|| DbErr::Migration("a count returned no row".to_owned()))?
            .try_get_by_index::<i64>(0)?;
        if lines > 0 {
            return Err(DbErr::Migration(format!(
                "the former schema has no place for {lines} line(s) of activity_log about a \
                 deleted attachment (attachment.deleted). Delete those lines, then roll back again."
            )));
        }

        add_check(manager, FORMER_TYPES).await
    }
}
