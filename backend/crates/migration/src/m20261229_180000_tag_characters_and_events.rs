//! Tags named after what they are about, and tags in the feed.
//!
//! `ck_tags_slug` lets `+`, `#` and `.` in: `c++` and `c#` are not `c`, and
//! `glibc-2.35` is a version. `+` and `#` never start a word, `.` separates
//! two of them like `-` does, and may also start the tag (`.net`).
//!
//! `activity_log` gets `tag.created`, `tag.renamed` and `tag.deleted`, on a
//! target of their own. `ck_activity_log_type_matches_target` compares the
//! start of the type with the target, so it covers them as it is.
//!
//! Both are changes of a check on an existing table. What the former checks
//! admitted, the new ones do too, so `up()` cannot fail on a row; `down()`
//! can, and refuses first (see there).

use sea_orm_migration::prelude::extension::postgres::PgBinOper;
use sea_orm_migration::prelude::*;

#[derive(DeriveIden, Clone, Copy)]
enum Tags {
    Table,
    Slug,
}

#[derive(DeriveIden, Clone, Copy)]
enum ActivityLog {
    Table,
    Type,
    TargetType,
}

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261229_180000_tag_characters_and_events"
    }
}

// Frozen here rather than imported, like every closed set of a migration.
const SLUG_PATTERN: &str = r"^\.?[a-z0-9][a-z0-9+#]*([.-][a-z0-9][a-z0-9+#]*)*$";
const FORMER_SLUG_PATTERN: &str = "^[a-z0-9]+(-[a-z0-9]+)*$";
const SLUG_MAX_CHARS: i32 = 32;

const FORMER_TYPES: [&str; 11] = [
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
];
const TAG_TYPES: [&str; 3] = ["tag.created", "tag.renamed", "tag.deleted"];
const FORMER_TARGET_TYPES: [&str; 4] = ["challenge", "note", "attachment", "member"];

const CK_SLUG: &str = "ck_tags_slug";
const CK_TYPE: &str = "ck_activity_log_type";
const CK_TARGET_TYPE: &str = "ck_activity_log_target_type";

/// Whether a slug has the format of `pattern`. On `slug::text`: the regex
/// operators of citext ignore case (see the taxonomy checks migration).
fn slug_matches(pattern: &str) -> Expr {
    Expr::expr(Func::cast_as(Expr::col(Tags::Slug), "text")).binary(PgBinOper::Regex, pattern)
}

fn slug_check(pattern: &str) -> Expr {
    slug_matches(pattern)
        .and(Expr::expr(Func::char_length(Expr::col(Tags::Slug))).lte(SLUG_MAX_CHARS))
}

/// Renders a check through sea-query, which quotes the values itself.
/// `TableAlterStatement` has no "add check" option, so the statement around
/// the expression is the only SQL written by hand, and it carries nothing but
/// a constant table name and a constant constraint name.
async fn add_check(
    manager: &SchemaManager<'_>,
    table: impl IntoIden,
    name: &str,
    check: Expr,
) -> Result<(), DbErr> {
    let table = table.into_iden();
    let mut condition = String::new();
    PostgresQueryBuilder.prepare_expr(&check, &mut condition);

    manager
        .get_connection()
        .execute_unprepared(&format!(
            r#"ALTER TABLE "{table}" ADD CONSTRAINT "{name}" CHECK ({condition})"#
        ))
        .await?;
    Ok(())
}

/// Drops the three checks that change. Each statement locks its table until
/// the end of the migration's transaction, so nothing is written between the
/// drop and the check that takes its place.
async fn drop_checks(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    for (table, name) in [
        (Tags::Table.into_iden(), CK_SLUG),
        (ActivityLog::Table.into_iden(), CK_TYPE),
        (ActivityLog::Table.into_iden(), CK_TARGET_TYPE),
    ] {
        manager
            .alter_table(Table::alter().table(table).drop_constraint(name).to_owned())
            .await?;
    }
    Ok(())
}

async fn count(
    manager: &SchemaManager<'_>,
    table: impl IntoIden,
    condition: Expr,
) -> Result<i64, DbErr> {
    manager
        .get_connection()
        .query_one(
            Query::select()
                .expr(Expr::col(Asterisk).count())
                .from(table.into_iden())
                .and_where(condition),
        )
        .await?
        .ok_or_else(|| DbErr::Migration("a count returned no row".to_owned()))?
        .try_get_by_index::<i64>(0)
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_checks(manager).await?;
        add_check(manager, Tags::Table, CK_SLUG, slug_check(SLUG_PATTERN)).await?;
        add_check(
            manager,
            ActivityLog::Table,
            CK_TYPE,
            Expr::col(ActivityLog::Type).is_in(FORMER_TYPES.into_iter().chain(TAG_TYPES)),
        )
        .await?;
        add_check(
            manager,
            ActivityLog::Table,
            CK_TARGET_TYPE,
            Expr::col(ActivityLog::TargetType)
                .is_in(FORMER_TARGET_TYPES.into_iter().chain(["tag"])),
        )
        .await
    }

    /// Refuses while a tag or a line of the feed needs the new checks: the
    /// former schema has no place for them, and neither a new name for a tag
    /// nor the loss of a line is this migration's to choose. The counts are
    /// taken once both tables are locked.
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_checks(manager).await?;

        let tags = count(
            manager,
            Tags::Table,
            slug_matches(FORMER_SLUG_PATTERN).not(),
        )
        .await?;
        let lines = count(
            manager,
            ActivityLog::Table,
            Expr::col(ActivityLog::Type).is_in(TAG_TYPES),
        )
        .await?;
        // The numbers and not the slugs: this text ends up in a log.
        if tags > 0 || lines > 0 {
            return Err(DbErr::Migration(format!(
                "the former schema has no place for {tags} tag(s) whose slug holds '+', '#' or \
                 '.', nor for {lines} line(s) of activity_log about a tag (tag.created, \
                 tag.renamed, tag.deleted). Rename or delete those tags, delete those lines, \
                 then roll back again."
            )));
        }

        add_check(
            manager,
            Tags::Table,
            CK_SLUG,
            slug_check(FORMER_SLUG_PATTERN),
        )
        .await?;
        add_check(
            manager,
            ActivityLog::Table,
            CK_TYPE,
            Expr::col(ActivityLog::Type).is_in(FORMER_TYPES),
        )
        .await?;
        add_check(
            manager,
            ActivityLog::Table,
            CK_TARGET_TYPE,
            Expr::col(ActivityLog::TargetType).is_in(FORMER_TARGET_TYPES),
        )
        .await
    }
}
