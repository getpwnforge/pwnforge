//! An address becomes unique once verified, not once typed. Any number of
//! registrations can wait on the same address, and the partial index decides
//! which one confirms it. The unique constraint over every row made an
//! address someone else had typed unavailable, and registration could not
//! hide that it was.
//!
//! `down()` puts the constraint back, which one address held twice prevents.
//! It first deletes the accounts nobody ever confirmed that hold an address
//! another account has a better claim to: one the cleanup of unverified
//! accounts keeps, such as the one that verified the address, or else the
//! oldest. Only accounts that cleanup deletes anyway are touched
//! (`admin_service::never_verified`, age aside). If an address is still held
//! twice after that, it refuses and changes nothing.

use sea_orm_migration::prelude::*;

#[derive(DeriveIden)]
enum UserEmails {
    Table,
    Id,
    UserId,
    Email,
    VerifiedAt,
}

#[derive(DeriveIden)]
enum Users {
    Table,
    Id,
    IsInstanceAdmin,
}

#[derive(DeriveIden)]
enum LegalAcceptances {
    Table,
    UserId,
    Method,
}

const CONSTRAINT: &str = "user_emails_email_key";
const VERIFIED_INDEX: &str = "idx_unique_verified_email";
const LOOKUP_INDEX: &str = "idx_user_emails_email";

/// The accounts the cleanup of unverified accounts deletes once old enough:
/// no verified address, not an administrator, not the account of the setup.
fn disposable() -> SelectStatement {
    Query::select()
        .column(Users::Id)
        .from(Users::Table)
        .and_where(Expr::col(Users::IsInstanceAdmin).eq(false))
        .and_where(
            Expr::col(Users::Id).not_in_subquery(
                Query::select()
                    .column(UserEmails::UserId)
                    .from(UserEmails::Table)
                    .and_where(Expr::col(UserEmails::VerifiedAt).is_not_null())
                    .to_owned(),
            ),
        )
        .and_where(
            Expr::col(Users::Id).not_in_subquery(
                Query::select()
                    .column(LegalAcceptances::UserId)
                    .from(LegalAcceptances::Table)
                    .and_where(Expr::col(LegalAcceptances::Method).eq("operator"))
                    .to_owned(),
            ),
        )
        .to_owned()
}

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261229_090000_verified_address_unique"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(UserEmails::Table)
                    .drop_constraint(CONSTRAINT)
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name(VERIFIED_INDEX)
                    .table(UserEmails::Table)
                    .col(UserEmails::Email)
                    .unique()
                    .and_where(Expr::col(UserEmails::VerifiedAt).is_not_null())
                    .to_owned(),
            )
            .await?;

        // The partial index does not serve a lookup of the accounts waiting
        // on an address.
        manager
            .create_index(
                Index::create()
                    .name(LOOKUP_INDEX)
                    .table(UserEmails::Table)
                    .col(UserEmails::Email)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();

        // Every address row, ranked within its address by who keeps it.
        let ranked = Query::select()
            .column(UserEmails::UserId)
            .expr_window_as(
                Func::cust("row_number"),
                WindowStatement::partition_by(UserEmails::Email)
                    // `false` sorts first: an account that counts, the one that
                    // verified the address included.
                    .order_by_expr(
                        Expr::col(UserEmails::UserId).in_subquery(disposable()),
                        Order::Asc,
                    )
                    .order_by(UserEmails::Id, Order::Asc)
                    .take(),
                "claim",
            )
            .from(UserEmails::Table)
            .to_owned();
        db.execute(
            Query::delete()
                .from_table(Users::Table)
                .and_where(Expr::col(Users::Id).in_subquery(disposable()))
                .and_where(
                    Expr::col(Users::Id).in_subquery(
                        Query::select()
                            .column(UserEmails::UserId)
                            .from_subquery(ranked, "ranked")
                            .and_where(Expr::col("claim").gt(1))
                            .to_owned(),
                    ),
                ),
        )
        .await?;

        let still_shared = db
            .query_all(
                Query::select()
                    .column(UserEmails::Email)
                    .from(UserEmails::Table)
                    .group_by_col(UserEmails::Email)
                    .cond_having(Expr::col(UserEmails::Id).count().gt(1)),
            )
            .await?
            .len();
        // The number and not the addresses: this text ends up in a log.
        if still_shared > 0 {
            return Err(DbErr::Migration(format!(
                "{still_shared} address(es) are held by several accounts that the cleanup of \
                 unverified accounts keeps (an administrator, or the account of the setup): \
                 remove or verify them before rolling this migration back"
            )));
        }

        for index in [VERIFIED_INDEX, LOOKUP_INDEX] {
            manager
                .drop_index(
                    Index::drop()
                        .name(index)
                        .table(UserEmails::Table)
                        .to_owned(),
                )
                .await?;
        }
        manager
            .alter_table(
                // PostgreSQL names it `CONSTRAINT`, as it did at first.
                Table::alter()
                    .table(UserEmails::Table)
                    .modify_column(ColumnDef::new(UserEmails::Email).unique_key())
                    .to_owned(),
            )
            .await
    }
}
