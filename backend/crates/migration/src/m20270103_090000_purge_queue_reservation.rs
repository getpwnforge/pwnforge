//! `object_purge_queue.reserved_bytes`: what an upload in progress holds of
//! the storage quotas.
//!
//! An upload queues its object before it sends a byte of it, so that a crash
//! leaves a row naming what is in the bucket. That row is also the only one
//! that knows the upload exists, so it carries the size too: the quotas add it
//! to the attachments already there. NULL on every other row, and once the
//! upload has failed.
//!
//! `down()` refuses while an upload holds a reservation.

use sea_orm_migration::prelude::*;

#[derive(DeriveIden)]
enum ObjectPurgeQueue {
    Table,
    Bucket,
    Target,
    ReservedBytes,
}

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20270103_090000_purge_queue_reservation"
    }
}

const CK_RESERVED: &str = "ck_object_purge_queue_reserved_bytes";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(ObjectPurgeQueue::Table)
                    .add_column(
                        ColumnDef::new(ObjectPurgeQueue::ReservedBytes)
                            .big_integer()
                            .null()
                            // Zero is an empty file. Only a single attachment
                            // is ever uploaded: a reservation on a prefix would
                            // count against no challenge.
                            .check(Check::named(
                                CK_RESERVED,
                                Expr::col(ObjectPurgeQueue::ReservedBytes)
                                    .is_null()
                                    .or(Expr::col(ObjectPurgeQueue::ReservedBytes)
                                        .gte(0)
                                        .and(Expr::col(ObjectPurgeQueue::Target).eq("key"))
                                        .and(
                                            Expr::col(ObjectPurgeQueue::Bucket).eq("attachments"),
                                        )),
                            )),
                    )
                    .to_owned(),
            )
            .await
    }

    /// The check goes first: dropping it locks the table until the end of the
    /// migration's transaction, so no upload starts between the count and the
    /// drop.
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(ObjectPurgeQueue::Table)
                    .drop_constraint(CK_RESERVED)
                    .to_owned(),
            )
            .await?;

        let uploads = manager
            .get_connection()
            .query_one(
                Query::select()
                    .expr(Expr::col(Asterisk).count())
                    .from(ObjectPurgeQueue::Table)
                    .and_where(Expr::col(ObjectPurgeQueue::ReservedBytes).is_not_null()),
            )
            .await?
            .ok_or_else(|| DbErr::Migration("a count returned no row".to_owned()))?
            .try_get_by_index::<i64>(0)?;
        if uploads > 0 {
            return Err(DbErr::Migration(format!(
                "{uploads} row(s) of object_purge_queue hold the reservation of an upload. Let \
                 the uploads end, and let the cleanup task take what a killed backend left of \
                 them, then roll back again."
            )));
        }

        manager
            .alter_table(
                Table::alter()
                    .table(ObjectPurgeQueue::Table)
                    .drop_column(ObjectPurgeQueue::ReservedBytes)
                    .to_owned(),
            )
            .await
    }
}
