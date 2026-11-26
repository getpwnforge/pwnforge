//! The taxonomy tables created ahead of time by the workspaces migration,
//! brought to what Phase 4 needs.
//!
//! `categories` loses `label`: the slug is the identity, and the label is
//! translated by the frontend, so a stored one would only be a second
//! spelling of the same name in one language. Both tables get checks on
//! their slugs, and `categories.color` takes the palette of teams and
//! workspaces.
//!
//! Runs in one transaction (sea-orm-migration's default on Postgres): a row
//! that breaks a check makes the migration fail and roll back whole. Nothing
//! is normalised first, because nothing has written these tables yet.

use sea_orm_migration::prelude::extension::postgres::PgBinOper;
use sea_orm_migration::prelude::*;

#[derive(DeriveIden, Clone, Copy)]
enum Categories {
    Table,
    Slug,
    Label,
    Color,
    DisplayOrder,
}

#[derive(DeriveIden, Clone, Copy)]
enum Tags {
    Table,
    WorkspaceId,
    Slug,
    IsSystem,
}

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261124_090000_taxonomy_checks"
    }
}

/// Frozen here rather than imported from `domain`, for the reason given in
/// the workspaces enum checks migration: a migration keeps describing the
/// schema it created. Mirrors `AccentColor::as_str()`.
const COLORS: [&str; 6] = ["ember", "blue", "violet", "teal", "rose", "amber"];

/// A category slug starts with a letter: it doubles as a translation key on
/// the frontend.
const CATEGORY_SLUG_PATTERN: &str = "^[a-z][a-z0-9]*(-[a-z0-9]+)*$";
const TAG_SLUG_PATTERN: &str = "^[a-z0-9]+(-[a-z0-9]+)*$";
const SLUG_MAX_CHARS: i32 = 32;

/// Format and length of a slug column.
///
/// The regex runs on `slug::text`, not on the citext column itself: the regex
/// operators of citext ignore case, so `'ABC' ~ '^[a-z]+$'` holds on a citext
/// value and the pattern would let uppercase through.
fn slug_check<C>(column: C, pattern: &str) -> Expr
where
    C: IntoIden + Copy + 'static,
{
    Expr::expr(Func::cast_as(Expr::col(column), "text"))
        .binary(PgBinOper::Regex, pattern)
        .and(Expr::expr(Func::char_length(Expr::col(column))).lte(SLUG_MAX_CHARS))
}

/// The five checks, with the table each one belongs to.
fn checks() -> [(DynIden, &'static str, Expr); 5] {
    [
        (
            Categories::Table.into_iden(),
            "ck_categories_slug",
            slug_check(Categories::Slug, CATEGORY_SLUG_PATTERN),
        ),
        (
            Categories::Table.into_iden(),
            "ck_categories_color",
            Expr::col(Categories::Color).is_in(COLORS),
        ),
        (
            Categories::Table.into_iden(),
            "ck_categories_display_order",
            Expr::col(Categories::DisplayOrder).gte(0),
        ),
        // A system tag belongs to no workspace, and a tag that belongs to
        // none is a system tag. With this, `is_system` restates
        // `workspace_id IS NULL`; the column stays so that the two partial
        // unique indexes keep reading as they do.
        (
            Tags::Table.into_iden(),
            "ck_tags_system_scope",
            Expr::col(Tags::IsSystem).eq(Expr::col(Tags::WorkspaceId).is_null()),
        ),
        (
            Tags::Table.into_iden(),
            "ck_tags_slug",
            slug_check(Tags::Slug, TAG_SLUG_PATTERN),
        ),
    ]
}

/// Renders a check through sea-query, which quotes the values itself.
/// `TableAlterStatement` has no "add check" option, so the statement around
/// the expression is the only SQL written by hand, and it carries nothing but
/// a constant table name and a constant constraint name.
fn add_check_sql(table: &DynIden, name: &str, check: &Expr) -> String {
    let mut condition = String::new();
    PostgresQueryBuilder.prepare_expr(check, &mut condition);

    format!(r#"ALTER TABLE "{table}" ADD CONSTRAINT "{name}" CHECK ({condition})"#)
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(Categories::Table)
                    .drop_column(Categories::Label)
                    .to_owned(),
            )
            .await?;

        let db = manager.get_connection();
        for (table, name, check) in checks() {
            db.execute_unprepared(&add_check_sql(&table, name, &check))
                .await?;
        }

        Ok(())
    }

    /// Drops the five checks and puts `label` back, filled with the slug:
    /// the labels dropped by `up()` were not kept anywhere, and the slug is
    /// the one value known to name the category.
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for (table, name, _) in checks() {
            manager
                .alter_table(Table::alter().table(table).drop_constraint(name).to_owned())
                .await?;
        }

        manager
            .alter_table(
                Table::alter()
                    .table(Categories::Table)
                    .add_column(ColumnDef::new(Categories::Label).text())
                    .to_owned(),
            )
            .await?;
        manager
            .exec_stmt(
                Query::update()
                    .table(Categories::Table)
                    .value(Categories::Label, Expr::col(Categories::Slug))
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Categories::Table)
                    .modify_column(ColumnDef::new(Categories::Label).text().not_null())
                    .to_owned(),
            )
            .await
    }
}
