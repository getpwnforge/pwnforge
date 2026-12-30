//! `flag_reveals`: who was shown a flag, which one, from where and when. One
//! row per reveal, committed before the flag leaves the server.
//!
//! What it keeps when something it names is deleted:
//!
//! - the challenge: the row stays, which is why `challenge_id` has no foreign
//!   key. A Member could otherwise read a flag, then delete the challenge and
//!   the trace with it;
//! - the account: the row stays without a name, nor an address
//!   (`ck_flag_reveals_no_orphan_ip`). The key alone would only clear the name,
//!   so a deletion that forgets the address is refused instead of leaving it;
//! - the workspace: the row goes, as nobody is left who may read it.
//!
//! And two checks on `challenges.flag_encrypted`, which nothing has written
//! yet, so neither can fail on the rows already there:
//!
//! - its length: 29 bytes of format around 1 to 512 characters, each of 4
//!   bytes at most;
//! - it exists on a solved challenge only, so that no way of taking a solve
//!   back leaves the flag behind.

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_query::QueryBuilder;

#[derive(DeriveIden)]
enum FlagReveals {
    Table,
    Id,
    WorkspaceId,
    ChallengeId,
    UserId,
    IpAddress,
    CreatedAt,
}

#[derive(DeriveIden)]
enum Workspaces {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Users {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Challenges {
    Table,
    FlagEncrypted,
    Status,
}

const FLAG_MIN_BYTES: i32 = 30;
const FLAG_MAX_BYTES: i32 = 2077;

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20270102_090000_flag_reveals"
    }
}

/// The two checks on `challenges`.
fn checks() -> [(&'static str, Expr); 2] {
    [
        (
            "ck_challenges_flag_length",
            Expr::expr(Func::cust("octet_length").arg(Expr::col(Challenges::FlagEncrypted)))
                .between(FLAG_MIN_BYTES, FLAG_MAX_BYTES),
        ),
        (
            "ck_challenges_flag_solved",
            Expr::col(Challenges::FlagEncrypted)
                .is_null()
                .or(Expr::col(Challenges::Status).eq("solved")),
        ),
    ]
}

/// Renders a check through sea-query, which quotes the values itself.
/// `TableAlterStatement` has no "add check" option, so the statement around
/// the expression is the only SQL written by hand, and it carries nothing but
/// constant names.
fn add_check_sql(name: &str, check: &Expr) -> String {
    let mut condition = String::new();
    PostgresQueryBuilder.prepare_expr(check, &mut condition);

    format!(r#"ALTER TABLE "challenges" ADD CONSTRAINT "{name}" CHECK ({condition})"#)
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(FlagReveals::Table)
                    .col(
                        ColumnDef::new(FlagReveals::Id)
                            .uuid()
                            .not_null()
                            .primary_key()
                            .default(Expr::cust("uuidv7()")),
                    )
                    .col(ColumnDef::new(FlagReveals::WorkspaceId).uuid().not_null())
                    .col(ColumnDef::new(FlagReveals::ChallengeId).uuid().not_null())
                    .col(ColumnDef::new(FlagReveals::UserId).uuid())
                    .col(ColumnDef::new(FlagReveals::IpAddress).inet())
                    .col(
                        ColumnDef::new(FlagReveals::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null()
                            .default(Expr::cust("now()")),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_flag_reveals_workspace_id")
                            .from(FlagReveals::Table, FlagReveals::WorkspaceId)
                            .to(Workspaces::Table, Workspaces::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_flag_reveals_user_id")
                            .from(FlagReveals::Table, FlagReveals::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .check(Check::named(
                        "ck_flag_reveals_no_orphan_ip",
                        Expr::col(FlagReveals::UserId)
                            .is_not_null()
                            .or(Expr::col(FlagReveals::IpAddress).is_null()),
                    ))
                    .to_owned(),
            )
            .await?;

        // The history of a workspace, newest first; also serves its cascade.
        manager
            .create_index(
                Index::create()
                    .name("idx_flag_reveals_workspace_created_at")
                    .table(FlagReveals::Table)
                    .col(FlagReveals::WorkspaceId)
                    .col((FlagReveals::CreatedAt, IndexOrder::Desc))
                    .col((FlagReveals::Id, IndexOrder::Desc))
                    .to_owned(),
            )
            .await?;
        // The history of one challenge.
        manager
            .create_index(
                Index::create()
                    .name("idx_flag_reveals_challenge_created_at")
                    .table(FlagReveals::Table)
                    .col(FlagReveals::ChallengeId)
                    .col((FlagReveals::CreatedAt, IndexOrder::Desc))
                    .to_owned(),
            )
            .await?;
        // The deletion of an account.
        manager
            .create_index(
                Index::create()
                    .name("idx_flag_reveals_user_id")
                    .table(FlagReveals::Table)
                    .col(FlagReveals::UserId)
                    .and_where(Expr::col(FlagReveals::UserId).is_not_null())
                    .to_owned(),
            )
            .await?;
        // The purge past the retention.
        manager
            .create_index(
                Index::create()
                    .name("idx_flag_reveals_created_at")
                    .table(FlagReveals::Table)
                    .col(FlagReveals::CreatedAt)
                    .to_owned(),
            )
            .await?;

        let db = manager.get_connection();
        for (name, check) in checks() {
            db.execute_unprepared(&add_check_sql(name, &check)).await?;
        }

        Ok(())
    }

    /// Loses the history of the reveals, which nothing brings back. The flags
    /// themselves stay.
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for (name, _) in checks() {
            manager
                .alter_table(
                    Table::alter()
                        .table(Challenges::Table)
                        .drop_constraint(name)
                        .to_owned(),
                )
                .await?;
        }
        // The indexes go with the table.
        manager
            .drop_table(Table::drop().table(FlagReveals::Table).to_owned())
            .await
    }
}
