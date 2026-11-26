//! `workspaces.key_salt`: the per-workspace salt of the key that will
//! encrypt `challenges.flag_encrypted`.
//!
//! A salt has to be unique, not secret. It sits next to the ciphertexts it
//! salts, in the same rows and the same backups; what keeps the flags
//! confidential is the master key, which never enters the database.
//!
//! The salt is never rewritten: it enters the derivation of every flag key of
//! its workspace, so changing it, or dropping it, makes every flag of that
//! workspace undecryptable. No code path may write it, and no DTO may carry
//! it. A deleted workspace takes its salt and its flags together.

use sea_orm_migration::prelude::extension::postgres::PgBinOper;
use sea_orm_migration::prelude::*;

#[derive(DeriveIden)]
enum Workspaces {
    Table,
    KeySalt,
}

#[derive(DeriveIden)]
enum Challenges {
    Table,
    FlagEncrypted,
}

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261124_093000_workspace_key_salt"
    }
}

const CK_KEY_SALT: &str = "ck_workspaces_key_salt";
const KEY_SALT_BYTES: i32 = 32;

/// 32 bytes, 244 of their bits random: `gen_random_uuid()` returns a version
/// 4 UUID, 122 bits of which come from the server's cryptographic random
/// source (the other 6 are its version and variant), and two of them are
/// concatenated. That is ample for a salt, and needs no extension: core
/// Postgres has no function returning random bytes, pgcrypto does.
///
/// Volatile, so `ADD COLUMN` evaluates it once per existing row: every
/// workspace already there gets a salt of its own, at the cost of rewriting
/// the table under an exclusive lock.
fn random_salt() -> Expr {
    let half = || Func::cust("uuid_send").arg(Func::cust("gen_random_uuid"));
    Expr::expr(half()).binary(PgBinOper::Concatenate, half())
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Workspaces::Table)
                    .add_column(
                        ColumnDef::new(Workspaces::KeySalt)
                            .binary()
                            .not_null()
                            .default(random_salt())
                            .check(Check::named(
                                CK_KEY_SALT,
                                Expr::expr(
                                    Func::cust("octet_length").arg(Expr::col(Workspaces::KeySalt)),
                                )
                                .eq(KEY_SALT_BYTES),
                            )),
                    )
                    .to_owned(),
            )
            .await
    }

    /// Refuses while any flag is encrypted: the salts dropped here could not
    /// be rebuilt, and an `up()` afterwards would draw new ones, under which
    /// those flags no longer decrypt.
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let flags = manager
            .get_connection()
            .query_one(
                Query::select()
                    .expr(Expr::col(Asterisk).count())
                    .from(Challenges::Table)
                    .and_where(Expr::col(Challenges::FlagEncrypted).is_not_null()),
            )
            .await?
            .ok_or_else(|| DbErr::Migration("a count returned no row".to_owned()))?
            .try_get_by_index::<i64>(0)?;
        if flags > 0 {
            return Err(DbErr::Migration(format!(
                "{flags} challenge(s) hold an encrypted flag, and dropping workspaces.key_salt \
                 would leave them undecryptable for good. Export those flags if they matter, \
                 clear them, then roll back again."
            )));
        }

        // The check goes with the column.
        manager
            .alter_table(
                Table::alter()
                    .table(Workspaces::Table)
                    .drop_column(Workspaces::KeySalt)
                    .to_owned(),
            )
            .await
    }
}
