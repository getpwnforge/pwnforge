//! `object_purge_queue`: what a deletion leaves in the buckets, written in
//! the deletion's own transaction and removed once the objects are gone. A
//! row that stays names objects the purge could not delete yet; the cleanup
//! task retries it. See `services::object_purge_service`.
//!
//! No foreign key: the rows outlive the entities they name, which is the
//! point. `path` is built from ids only, never from a name or an address.
//!
//! `down()` refuses while the queue holds rows: dropping them would leave
//! their objects in the buckets with nothing left to name them.

use sea_orm_migration::prelude::*;

#[derive(DeriveIden)]
enum ObjectPurgeQueue {
    Table,
    Id,
    Bucket,
    Target,
    Path,
    Attempts,
    LastError,
    NextAttemptAt,
    CreatedAt,
}

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261114_090000_object_purge_queue"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(ObjectPurgeQueue::Table)
                    .col(
                        ColumnDef::new(ObjectPurgeQueue::Id)
                            .uuid()
                            .not_null()
                            .default(Expr::cust("uuidv7()"))
                            .primary_key(),
                    )
                    .col(ColumnDef::new(ObjectPurgeQueue::Bucket).text().not_null())
                    .col(ColumnDef::new(ObjectPurgeQueue::Target).text().not_null())
                    .col(ColumnDef::new(ObjectPurgeQueue::Path).text().not_null())
                    .col(
                        ColumnDef::new(ObjectPurgeQueue::Attempts)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(ColumnDef::new(ObjectPurgeQueue::LastError).text())
                    .col(
                        ColumnDef::new(ObjectPurgeQueue::NextAttemptAt)
                            .timestamp_with_time_zone()
                            .not_null()
                            .default(Expr::cust("now()")),
                    )
                    .col(
                        ColumnDef::new(ObjectPurgeQueue::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null()
                            .default(Expr::cust("now()")),
                    )
                    .check(Check::named(
                        "ck_object_purge_queue_bucket",
                        Expr::col(ObjectPurgeQueue::Bucket).is_in(["avatars", "attachments"]),
                    ))
                    // `prefix` is all that is written today. `key` is kept for
                    // the single attachments of Phase 4, so that adding them
                    // needs no change to this table.
                    .check(Check::named(
                        "ck_object_purge_queue_target",
                        Expr::col(ObjectPurgeQueue::Target).is_in(["prefix", "key"]),
                    ))
                    // Mirrors the guard in `ObjectStore::delete_prefix`: a prefix
                    // ends with `/` or `-`, which also rules out the empty prefix
                    // that would cover a whole bucket.
                    .check(Check::named(
                        "ck_object_purge_queue_path",
                        Expr::col(ObjectPurgeQueue::Path).ne("").and(
                            Expr::col(ObjectPurgeQueue::Target)
                                .ne("prefix")
                                .or(Expr::col(ObjectPurgeQueue::Path).like("%/"))
                                .or(Expr::col(ObjectPurgeQueue::Path).like("%-")),
                        ),
                    ))
                    .to_owned(),
            )
            .await?;

        // What the retry pass selects: the rows that are due.
        manager
            .create_index(
                Index::create()
                    .name("idx_object_purge_queue_next_attempt_at")
                    .table(ObjectPurgeQueue::Table)
                    .col(ObjectPurgeQueue::NextAttemptAt)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let rows = manager
            .get_connection()
            .query_one(
                Query::select()
                    .expr(Expr::col(Asterisk).count())
                    .from(ObjectPurgeQueue::Table),
            )
            .await?
            .ok_or_else(|| DbErr::Migration("a count returned no row".to_owned()))?
            .try_get_by_index::<i64>(0)?;
        if rows > 0 {
            return Err(DbErr::Migration(format!(
                "object_purge_queue holds {rows} pending purge(s), and dropping it would leave \
                 their objects in the buckets with nothing naming them. Let the cleanup task \
                 drain it, or delete those objects and rows by hand, then roll back again."
            )));
        }

        // The index goes with the table.
        manager
            .drop_table(Table::drop().table(ObjectPurgeQueue::Table).to_owned())
            .await
    }
}
