//! Drops `idx_activity_log_target`, made for the history of a challenge. That
//! history reads `challenge_id` since `m20270104_091000`, which also finds the
//! lines about its notes and its files, and nothing else looks a line up by its
//! target. The index was still written with every line of the feed.
//!
//! The deletion of an account does look for the guest an arrival is about, in
//! the same pass as for who invited them (`activity_service::forget_arrivals`).
//! That name is in the payload, where this index does not reach.

use sea_orm_migration::prelude::*;

#[derive(DeriveIden)]
enum ActivityLog {
    Table,
    TargetType,
    TargetId,
    CreatedAt,
}

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20270105_090000_drop_activity_log_target_index"
    }
}

const INDEX: &str = "idx_activity_log_target";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_index(Index::drop().name(INDEX).to_owned())
            .await
    }

    /// The index as `m20261124_092000_activity_log` creates it.
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_index(
                Index::create()
                    .name(INDEX)
                    .table(ActivityLog::Table)
                    .col(ActivityLog::TargetType)
                    .col(ActivityLog::TargetId)
                    .col((ActivityLog::CreatedAt, IndexOrder::Desc))
                    .and_where(Expr::col(ActivityLog::TargetId).is_not_null())
                    .to_owned(),
            )
            .await
    }
}
