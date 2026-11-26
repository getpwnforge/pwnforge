//! `challenges` and the six tables hanging off it: assignments, tags, notes,
//! the tags of notes, and attachments.
//!
//! Every closed set is a text column with a CHECK, as on `workspaces`, rather
//! than a Postgres enum type. Every slug check runs on `slug::text`: the
//! regex operators of citext ignore case (see the taxonomy checks migration).
//!
//! No row stores an object key. The key of an attachment is computed from
//! its ids (`{workspace_id}/{challenge_id}/{attachment_id}`), which is why a
//! challenge holding attachments must never change workspace; see
//! `fk_challenge_attachments_challenge`.

use sea_orm_migration::prelude::extension::postgres::PgBinOper;
use sea_orm_migration::prelude::*;

#[derive(DeriveIden)]
enum Users {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Workspaces {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Categories {
    Table,
    Slug,
}

#[derive(DeriveIden)]
enum Tags {
    Table,
    Id,
}

#[derive(DeriveIden, Clone, Copy)]
enum Challenges {
    Table,
    Id,
    WorkspaceId,
    Slug,
    Name,
    Description,
    ConnectionInfo,
    ExternalUrl,
    Category,
    Difficulty,
    Points,
    Status,
    FlagEncrypted,
    CreatedBy,
    SolvedBy,
    SolvedAt,
    CreatedAt,
    UpdatedAt,
    TimeToSolveSecs,
}

#[derive(DeriveIden)]
enum ChallengeAssignments {
    Table,
    ChallengeId,
    UserId,
    AssignedAt,
}

#[derive(DeriveIden)]
enum ChallengeTags {
    Table,
    ChallengeId,
    TagId,
}

#[derive(DeriveIden, Clone, Copy)]
enum ChallengeNotes {
    Table,
    Id,
    ChallengeId,
    AuthorId,
    Kind,
    Title,
    Body,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum ChallengeNoteTags {
    Table,
    NoteId,
    TagId,
}

#[derive(DeriveIden, Clone, Copy)]
enum ChallengeAttachments {
    Table,
    Id,
    WorkspaceId,
    ChallengeId,
    UploaderId,
    Filename,
    ContentType,
    SizeBytes,
    Sha256,
    CreatedAt,
}

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261124_091000_challenges"
    }
}

// Frozen here rather than imported, like every closed set of a migration.
const STATUSES: [&str; 4] = ["todo", "in_progress", "solved", "blocked"];
const DIFFICULTIES: [&str; 4] = ["easy", "medium", "hard", "insane"];
const NOTE_KINDS: [&str; 7] = [
    "analysis",
    "plan",
    "gotcha",
    "idea",
    "finding",
    "reference",
    "other",
];

const SLUG_PATTERN: &str = "^[a-z0-9]+(-[a-z0-9]+)*$";
const SLUG_MAX_CHARS: i32 = 80;
const NAME_MAX_CHARS: i32 = 200;
const DESCRIPTION_MAX_CHARS: i32 = 20_000;
const CONNECTION_INFO_MAX_CHARS: i32 = 2_000;
/// The bound of `ck_workspaces_event_url`, for the same kind of value.
const EXTERNAL_URL_MAX_CHARS: i32 = 2_048;
const NOTE_TITLE_MAX_CHARS: i32 = 200;
const NOTE_BODY_MAX_CHARS: i32 = 100_000;
const FILENAME_MAX_CHARS: i32 = 255;
const CONTENT_TYPE_MAX_CHARS: i32 = 255;

/// A path separator, a backslash, or a control character.
const FILENAME_FORBIDDEN: &str = r"[/\\[:cntrl:]]";
/// The bidirectional embeddings, overrides and isolates (U+202A to U+202E,
/// U+2066 to U+2069). They reorder what is displayed, so that
/// `invoice<U+202E>fdp.exe` reads as `invoiceexe.pdf`. `[:cntrl:]` does not
/// cover them: they are format characters, not control characters. Written
/// as regex escapes, never as the characters themselves, which would be
/// invisible in this file.
const FILENAME_BIDI: &str = r"[\u202A-\u202E\u2066-\u2069]";

/// Not blank, and at most `max` characters.
fn named<C>(column: C, max: i32) -> Expr
where
    C: IntoIden + Copy + 'static,
{
    Expr::expr(Func::cust("btrim").arg(Expr::col(column)))
        .ne("")
        .and(Expr::expr(Func::char_length(Expr::col(column))).lte(max))
}

/// At most `max` characters. NULL passes, as it does every CHECK.
fn at_most<C>(column: C, max: i32) -> Expr
where
    C: IntoIden + 'static,
{
    Expr::expr(Func::char_length(Expr::col(column))).lte(max)
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(Challenges::Table)
                    .col(
                        ColumnDef::new(Challenges::Id)
                            .uuid()
                            .not_null()
                            .default(Expr::cust("uuidv7()"))
                            .primary_key(),
                    )
                    .col(ColumnDef::new(Challenges::WorkspaceId).uuid().not_null())
                    .col(ColumnDef::new(Challenges::Slug).custom("citext").not_null())
                    .col(ColumnDef::new(Challenges::Name).text().not_null())
                    .col(ColumnDef::new(Challenges::Description).text())
                    // Free text: a host and port, an `nc` line, an SSH command.
                    // Not a URL, so not constrained like one.
                    .col(ColumnDef::new(Challenges::ConnectionInfo).text())
                    .col(ColumnDef::new(Challenges::ExternalUrl).text())
                    .col(
                        ColumnDef::new(Challenges::Category)
                            .custom("citext")
                            .not_null(),
                    )
                    // Nullable: many events never publish one.
                    .col(ColumnDef::new(Challenges::Difficulty).text())
                    .col(
                        ColumnDef::new(Challenges::Points)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(Challenges::Status)
                            .text()
                            .not_null()
                            .default("todo"),
                    )
                    .col(ColumnDef::new(Challenges::FlagEncrypted).binary())
                    .col(ColumnDef::new(Challenges::CreatedBy).uuid())
                    .col(ColumnDef::new(Challenges::SolvedBy).uuid())
                    .col(ColumnDef::new(Challenges::SolvedAt).timestamp_with_time_zone())
                    .col(
                        ColumnDef::new(Challenges::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null()
                            .default(Expr::cust("now()")),
                    )
                    .col(
                        ColumnDef::new(Challenges::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null()
                            .default(Expr::cust("now()")),
                    )
                    // Seconds rather than an interval: the entity generator
                    // maps interval to String, which sqlx cannot decode. Both
                    // functions involved are IMMUTABLE, as a generated column
                    // requires. Negative for an imported challenge solved
                    // before it was created here, which is allowed: nothing
                    // orders `solved_at` after `created_at`.
                    .col(
                        ColumnDef::new(Challenges::TimeToSolveSecs)
                            .big_integer()
                            .generated(
                                Func::cast_as(
                                    Func::cust("date_part").arg("epoch").arg(
                                        Expr::col(Challenges::SolvedAt)
                                            .sub(Expr::col(Challenges::CreatedAt)),
                                    ),
                                    "bigint",
                                ),
                                true,
                            ),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_challenges_workspace_id")
                            .from(Challenges::Table, Challenges::WorkspaceId)
                            .to(Workspaces::Table, Workspaces::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    // RESTRICT: a category in use cannot disappear from under
                    // its challenges.
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_challenges_category")
                            .from(Challenges::Table, Challenges::Category)
                            .to(Categories::Table, Categories::Slug)
                            .on_delete(ForeignKeyAction::Restrict),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_challenges_created_by")
                            .from(Challenges::Table, Challenges::CreatedBy)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_challenges_solved_by")
                            .from(Challenges::Table, Challenges::SolvedBy)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .check(Check::named(
                        "ck_challenges_slug",
                        Expr::expr(Func::cast_as(Expr::col(Challenges::Slug), "text"))
                            .binary(PgBinOper::Regex, SLUG_PATTERN)
                            .and(at_most(Challenges::Slug, SLUG_MAX_CHARS)),
                    ))
                    .check(Check::named(
                        "ck_challenges_name",
                        named(Challenges::Name, NAME_MAX_CHARS),
                    ))
                    .check(Check::named(
                        "ck_challenges_description_length",
                        at_most(Challenges::Description, DESCRIPTION_MAX_CHARS),
                    ))
                    .check(Check::named(
                        "ck_challenges_connection_info_length",
                        at_most(Challenges::ConnectionInfo, CONNECTION_INFO_MAX_CHARS),
                    ))
                    // As `ck_workspaces_event_url`: the service will store the
                    // parsed form, whose scheme is always lowercase, so no
                    // case-insensitive match. Never a `javascript:` link.
                    .check(Check::named(
                        "ck_challenges_external_url",
                        at_most(Challenges::ExternalUrl, EXTERNAL_URL_MAX_CHARS).and(
                            Expr::col(Challenges::ExternalUrl)
                                .binary(PgBinOper::Regex, "^https?://"),
                        ),
                    ))
                    .check(Check::named(
                        "ck_challenges_difficulty",
                        Expr::col(Challenges::Difficulty).is_in(DIFFICULTIES),
                    ))
                    .check(Check::named(
                        "ck_challenges_points",
                        Expr::col(Challenges::Points).gte(0),
                    ))
                    .check(Check::named(
                        "ck_challenges_status",
                        Expr::col(Challenges::Status).is_in(STATUSES),
                    ))
                    // Solved if and only if dated. The solver may be NULL on a
                    // solved challenge once their account is gone.
                    .check(Check::named(
                        "ck_challenges_solved_at",
                        Expr::col(Challenges::Status)
                            .eq("solved")
                            .eq(Expr::col(Challenges::SolvedAt).is_not_null()),
                    ))
                    .check(Check::named(
                        "ck_challenges_solved_by",
                        Expr::col(Challenges::SolvedBy)
                            .is_null()
                            .or(Expr::col(Challenges::Status).eq("solved")),
                    ))
                    // Target of the composite key from challenge_attachments.
                    // `id` alone is already unique; the pair is what a foreign
                    // key can point at. A UNIQUE constraint rather than a
                    // unique index: information_schema names no constraint
                    // behind a key that points at a bare index, and the
                    // entity generator then pairs every column of the key
                    // with every referenced one.
                    .index(
                        Index::create()
                            .name("idx_challenges_unique_workspace_id_id")
                            .col(Challenges::WorkspaceId)
                            .col(Challenges::Id)
                            .unique(),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_challenges_unique_slug_per_workspace")
                    .table(Challenges::Table)
                    .col(Challenges::WorkspaceId)
                    .col(Challenges::Slug)
                    .unique()
                    .to_owned(),
            )
            .await?;
        // The filtered lists of the board.
        manager
            .create_index(
                Index::create()
                    .name("idx_challenges_workspace_status")
                    .table(Challenges::Table)
                    .col(Challenges::WorkspaceId)
                    .col(Challenges::Status)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_challenges_workspace_category")
                    .table(Challenges::Table)
                    .col(Challenges::WorkspaceId)
                    .col(Challenges::Category)
                    .to_owned(),
            )
            .await?;
        // The statistics of Phase 7: solves over time, per workspace and per
        // user.
        manager
            .create_index(
                Index::create()
                    .name("idx_challenges_workspace_solved_at")
                    .table(Challenges::Table)
                    .col(Challenges::WorkspaceId)
                    .col(Challenges::SolvedAt)
                    .and_where(Expr::col(Challenges::SolvedAt).is_not_null())
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_challenges_solved_by")
                    .table(Challenges::Table)
                    .col(Challenges::SolvedBy)
                    .col(Challenges::SolvedAt)
                    .and_where(Expr::col(Challenges::SolvedBy).is_not_null())
                    .to_owned(),
            )
            .await?;
        // What SET NULL scans when an account is deleted.
        manager
            .create_index(
                Index::create()
                    .name("idx_challenges_created_by")
                    .table(Challenges::Table)
                    .col(Challenges::CreatedBy)
                    .and_where(Expr::col(Challenges::CreatedBy).is_not_null())
                    .to_owned(),
            )
            .await?;

        // No `assigned_by`: a single key to users keeps the generated entity
        // free of patches, and who assigned is in activity_log.
        manager
            .create_table(
                Table::create()
                    .table(ChallengeAssignments::Table)
                    .col(
                        ColumnDef::new(ChallengeAssignments::ChallengeId)
                            .uuid()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ChallengeAssignments::UserId)
                            .uuid()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ChallengeAssignments::AssignedAt)
                            .timestamp_with_time_zone()
                            .not_null()
                            .default(Expr::cust("now()")),
                    )
                    .primary_key(
                        Index::create()
                            .col(ChallengeAssignments::ChallengeId)
                            .col(ChallengeAssignments::UserId),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_challenge_assignments_challenge_id")
                            .from(
                                ChallengeAssignments::Table,
                                ChallengeAssignments::ChallengeId,
                            )
                            .to(Challenges::Table, Challenges::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_challenge_assignments_user_id")
                            .from(ChallengeAssignments::Table, ChallengeAssignments::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_challenge_assignments_user_id")
                    .table(ChallengeAssignments::Table)
                    .col(ChallengeAssignments::UserId)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(ChallengeTags::Table)
                    .col(ColumnDef::new(ChallengeTags::ChallengeId).uuid().not_null())
                    .col(ColumnDef::new(ChallengeTags::TagId).uuid().not_null())
                    .primary_key(
                        Index::create()
                            .col(ChallengeTags::ChallengeId)
                            .col(ChallengeTags::TagId),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_challenge_tags_challenge_id")
                            .from(ChallengeTags::Table, ChallengeTags::ChallengeId)
                            .to(Challenges::Table, Challenges::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_challenge_tags_tag_id")
                            .from(ChallengeTags::Table, ChallengeTags::TagId)
                            .to(Tags::Table, Tags::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_challenge_tags_tag_id")
                    .table(ChallengeTags::Table)
                    .col(ChallengeTags::TagId)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(ChallengeNotes::Table)
                    .col(
                        ColumnDef::new(ChallengeNotes::Id)
                            .uuid()
                            .not_null()
                            .default(Expr::cust("uuidv7()"))
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(ChallengeNotes::ChallengeId)
                            .uuid()
                            .not_null(),
                    )
                    .col(ColumnDef::new(ChallengeNotes::AuthorId).uuid())
                    .col(
                        ColumnDef::new(ChallengeNotes::Kind)
                            .text()
                            .not_null()
                            .default("other"),
                    )
                    .col(ColumnDef::new(ChallengeNotes::Title).text().not_null())
                    .col(
                        ColumnDef::new(ChallengeNotes::Body)
                            .text()
                            .not_null()
                            .default(""),
                    )
                    .col(
                        ColumnDef::new(ChallengeNotes::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null()
                            .default(Expr::cust("now()")),
                    )
                    .col(
                        ColumnDef::new(ChallengeNotes::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null()
                            .default(Expr::cust("now()")),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_challenge_notes_challenge_id")
                            .from(ChallengeNotes::Table, ChallengeNotes::ChallengeId)
                            .to(Challenges::Table, Challenges::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_challenge_notes_author_id")
                            .from(ChallengeNotes::Table, ChallengeNotes::AuthorId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .check(Check::named(
                        "ck_challenge_notes_kind",
                        Expr::col(ChallengeNotes::Kind).is_in(NOTE_KINDS),
                    ))
                    .check(Check::named(
                        "ck_challenge_notes_title",
                        named(ChallengeNotes::Title, NOTE_TITLE_MAX_CHARS),
                    ))
                    .check(Check::named(
                        "ck_challenge_notes_body_length",
                        at_most(ChallengeNotes::Body, NOTE_BODY_MAX_CHARS),
                    ))
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_challenge_notes_challenge_id")
                    .table(ChallengeNotes::Table)
                    .col(ChallengeNotes::ChallengeId)
                    .col(ChallengeNotes::CreatedAt)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_challenge_notes_author_id")
                    .table(ChallengeNotes::Table)
                    .col(ChallengeNotes::AuthorId)
                    .and_where(Expr::col(ChallengeNotes::AuthorId).is_not_null())
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(ChallengeNoteTags::Table)
                    .col(ColumnDef::new(ChallengeNoteTags::NoteId).uuid().not_null())
                    .col(ColumnDef::new(ChallengeNoteTags::TagId).uuid().not_null())
                    .primary_key(
                        Index::create()
                            .col(ChallengeNoteTags::NoteId)
                            .col(ChallengeNoteTags::TagId),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_challenge_note_tags_note_id")
                            .from(ChallengeNoteTags::Table, ChallengeNoteTags::NoteId)
                            .to(ChallengeNotes::Table, ChallengeNotes::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_challenge_note_tags_tag_id")
                            .from(ChallengeNoteTags::Table, ChallengeNoteTags::TagId)
                            .to(Tags::Table, Tags::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_challenge_note_tags_tag_id")
                    .table(ChallengeNoteTags::Table)
                    .col(ChallengeNoteTags::TagId)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(ChallengeAttachments::Table)
                    .col(
                        ColumnDef::new(ChallengeAttachments::Id)
                            .uuid()
                            .not_null()
                            .default(Expr::cust("uuidv7()"))
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(ChallengeAttachments::WorkspaceId)
                            .uuid()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ChallengeAttachments::ChallengeId)
                            .uuid()
                            .not_null(),
                    )
                    .col(ColumnDef::new(ChallengeAttachments::UploaderId).uuid())
                    .col(
                        ColumnDef::new(ChallengeAttachments::Filename)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ChallengeAttachments::ContentType)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ChallengeAttachments::SizeBytes)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ChallengeAttachments::Sha256)
                            .binary()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ChallengeAttachments::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null()
                            .default(Expr::cust("now()")),
                    )
                    // Composite, so that the row alone gives the object key.
                    // RESTRICT on update: a challenge holding attachments
                    // cannot change workspace, since the key starts with
                    // workspace_id. A challenge without any still could;
                    // nothing writes `challenges.workspace_id` after the
                    // insert, and a SeaORM update only writes the fields it
                    // sets.
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_challenge_attachments_challenge")
                            .from(
                                ChallengeAttachments::Table,
                                (
                                    ChallengeAttachments::WorkspaceId,
                                    ChallengeAttachments::ChallengeId,
                                ),
                            )
                            .to(Challenges::Table, (Challenges::WorkspaceId, Challenges::Id))
                            .on_delete(ForeignKeyAction::Cascade)
                            .on_update(ForeignKeyAction::Restrict),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_challenge_attachments_uploader_id")
                            .from(
                                ChallengeAttachments::Table,
                                ChallengeAttachments::UploaderId,
                            )
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    // The name is shown and offered as the download name, so
                    // it may not carry a path, a control character or a
                    // bidirectional override.
                    .check(Check::named(
                        "ck_challenge_attachments_filename",
                        Expr::expr(Func::char_length(Expr::col(ChallengeAttachments::Filename)))
                            .between(1, FILENAME_MAX_CHARS)
                            .and(
                                Expr::col(ChallengeAttachments::Filename)
                                    .binary(PgBinOper::Regex, FILENAME_FORBIDDEN)
                                    .not(),
                            )
                            .and(
                                Expr::col(ChallengeAttachments::Filename)
                                    .binary(PgBinOper::Regex, FILENAME_BIDI)
                                    .not(),
                            )
                            .and(Expr::col(ChallengeAttachments::Filename).is_not_in([".", ".."])),
                    ))
                    .check(Check::named(
                        "ck_challenge_attachments_content_type",
                        Expr::col(ChallengeAttachments::ContentType)
                            .binary(PgBinOper::Regex, "^[a-z0-9.+-]+/[a-z0-9.+-]+$")
                            .and(at_most(
                                ChallengeAttachments::ContentType,
                                CONTENT_TYPE_MAX_CHARS,
                            )),
                    ))
                    .check(Check::named(
                        "ck_challenge_attachments_size",
                        Expr::col(ChallengeAttachments::SizeBytes).gte(0),
                    ))
                    .check(Check::named(
                        "ck_challenge_attachments_sha256",
                        Expr::expr(
                            Func::cust("octet_length").arg(Expr::col(ChallengeAttachments::Sha256)),
                        )
                        .eq(32),
                    ))
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_challenge_attachments_challenge")
                    .table(ChallengeAttachments::Table)
                    .col(ChallengeAttachments::WorkspaceId)
                    .col(ChallengeAttachments::ChallengeId)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_challenge_attachments_uploader_id")
                    .table(ChallengeAttachments::Table)
                    .col(ChallengeAttachments::UploaderId)
                    .and_where(Expr::col(ChallengeAttachments::UploaderId).is_not_null())
                    .to_owned(),
            )
            .await
    }

    /// Children first, so every referencing table is gone before the table
    /// it points at. The indexes go with their tables.
    ///
    /// Dropping `challenge_attachments` forgets attachments whose objects may
    /// still be in the bucket. Rolling back an instance that has stored some
    /// means purging the `{workspace_id}/` prefixes of the attachments bucket
    /// first; the workspace purge already queues them.
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in [
            ChallengeAttachments::Table.into_iden(),
            ChallengeNoteTags::Table.into_iden(),
            ChallengeNotes::Table.into_iden(),
            ChallengeTags::Table.into_iden(),
            ChallengeAssignments::Table.into_iden(),
            Challenges::Table.into_iden(),
        ] {
            manager
                .drop_table(Table::drop().table(table).to_owned())
                .await?;
        }
        Ok(())
    }
}
