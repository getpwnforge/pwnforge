//! `challenges.search_text`: the name and the description of a challenge, as
//! the search compares them. Decomposed (NFD), without the accents that come
//! apart, lowercased, `œ` and `æ` written out.
//!
//! Generated, so that nothing that writes a challenge can leave it behind. The
//! service puts what is searched through the same expression
//! (`services::search_text`), and a test holds the two together.
//!
//! Every function is built into PostgreSQL and immutable: no extension, which
//! a hosted database may refuse. The collation of `lower` is named, because the
//! one of the database decides otherwise whether `É` has a lowercase at all.
//!
//! Rewrites the table under an exclusive lock: 8 s for 32,000 challenges.

use sea_orm_migration::prelude::*;

#[derive(DeriveIden, Clone, Copy)]
enum Challenges {
    Table,
    Name,
    Description,
    SearchText,
}

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20270104_090000_challenge_search_text"
    }
}

/// The combining marks NFD takes off the Latin letters. As a regex escape: the
/// characters themselves would be invisible here.
const ACCENTS: &str = r"[\u0300-\u036f]";

/// A line break between the two: no word that is searched holds one, so none is
/// found across them.
fn name_and_description() -> Expr {
    Expr::col(Challenges::Name)
        .binary(BinOper::Custom("||"), Expr::val("\n"))
        .binary(
            BinOper::Custom("||"),
            Func::coalesce([Expr::col(Challenges::Description), Expr::val("")]),
        )
}

/// Frozen here, like every expression of a migration.
fn normalised(text: Expr) -> Expr {
    // Qualified: bare, `normalize` is a keyword that takes no string.
    let decomposed = Func::cust("pg_catalog.normalize").arg(text).arg("NFD");
    let bare = Func::cust("regexp_replace")
        .arg(decomposed)
        .arg(ACCENTS)
        .arg("")
        .arg("g");
    let lower = Func::lower(Expr::cust_with_expr(r#"$1 COLLATE "pg_c_utf8""#, bare));
    let written_out = [("œ", "oe"), ("æ", "ae")]
        .into_iter()
        .fold(lower, |text, (from, to)| {
            Func::cust("replace").arg(text).arg(from).arg(to)
        });
    written_out.into()
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Challenges::Table)
                    .add_column(
                        ColumnDef::new(Challenges::SearchText)
                            .text()
                            .not_null()
                            .generated(normalised(name_and_description()), true),
                    )
                    .to_owned(),
            )
            .await
    }

    /// Loses nothing: the column comes from the two others.
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Challenges::Table)
                    .drop_column(Challenges::SearchText)
                    .to_owned(),
            )
            .await
    }
}
