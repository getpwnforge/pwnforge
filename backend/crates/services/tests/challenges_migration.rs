//! The migration that creates `challenges` and its six child tables: what
//! each check admits and refuses, the generated `time_to_solve_secs`, how far
//! the composite key keeps a challenge in its workspace, the cascades,
//! `down()`, and the ablation of each check.
//!
//! Works in a throwaway database migrated up to the migration before this
//! one. CI provisions the instance and sets `DATABASE_URL`; locally the dev
//! compose exposes one.

use chrono::{DateTime, Duration, TimeZone, Utc};
use migration::{MigratorTrait, SchemaManager};
use sea_orm::sea_query::{Alias, Expr, ExprTrait, InsertStatement, Query};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};
use uuid::Uuid;

#[path = "common/checks.rs"]
mod checks;
#[path = "common/fixtures.rs"]
mod fixtures;
#[path = "common/migrations.rs"]
mod migrations;
#[path = "common/scratch.rs"]
mod scratch;

use checks::{assert_refused_by, check_names, drop_check};
use fixtures::{insert_user, insert_workspace};
use migrations::position_of;
use scratch::in_scratch_database;

const MIGRATION: &str = "m20261124_091000_challenges";

const TABLES: [&str; 6] = [
    "challenges",
    "challenge_assignments",
    "challenge_tags",
    "challenge_notes",
    "challenge_note_tags",
    "challenge_attachments",
];

const CHALLENGE_CHECKS: [&str; 10] = [
    "ck_challenges_connection_info_length",
    "ck_challenges_description_length",
    "ck_challenges_difficulty",
    "ck_challenges_external_url",
    "ck_challenges_name",
    "ck_challenges_points",
    "ck_challenges_slug",
    "ck_challenges_solved_at",
    "ck_challenges_solved_by",
    "ck_challenges_status",
];
const NOTE_CHECKS: [&str; 3] = [
    "ck_challenge_notes_body_length",
    "ck_challenge_notes_kind",
    "ck_challenge_notes_title",
];
const ATTACHMENT_CHECKS: [&str; 4] = [
    "ck_challenge_attachments_content_type",
    "ck_challenge_attachments_filename",
    "ck_challenge_attachments_sha256",
    "ck_challenge_attachments_size",
];

/// The table a check belongs to, from its name.
fn table_of(check: &str) -> &'static str {
    if check.starts_with("ck_challenge_notes_") {
        "challenge_notes"
    } else if check.starts_with("ck_challenge_attachments_") {
        "challenge_attachments"
    } else {
        "challenges"
    }
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 1, 12, 0, 0).unwrap()
}

/// A valid challenge, varied field by field by the cases below.
#[derive(Clone)]
struct NewChallenge {
    id: Uuid,
    workspace: Uuid,
    slug: String,
    name: String,
    description: Option<String>,
    connection_info: Option<String>,
    external_url: Option<String>,
    category: &'static str,
    difficulty: Option<&'static str>,
    points: i32,
    status: &'static str,
    created_by: Option<Uuid>,
    solved_by: Option<Uuid>,
    solved_at: Option<DateTime<Utc>>,
}

fn challenge(workspace: Uuid) -> NewChallenge {
    let id = Uuid::now_v7();
    NewChallenge {
        id,
        workspace,
        slug: format!("c-{}", id.simple()),
        name: "Baby ROP".to_owned(),
        description: None,
        connection_info: None,
        external_url: None,
        category: "pwn",
        difficulty: None,
        points: 100,
        status: "todo",
        created_by: None,
        solved_by: None,
        solved_at: None,
    }
}

impl NewChallenge {
    fn label(&self) -> String {
        format!(
            "challenge (slug {}, name {}, description {}, connection_info {}, \
             external_url {}, difficulty {:?}, points {}, status {}, solved_by {:?}, \
             solved_at {:?})",
            shown(&self.slug),
            shown(&self.name),
            shown_opt(&self.description),
            shown_opt(&self.connection_info),
            shown_opt(&self.external_url),
            self.difficulty,
            self.points,
            self.status,
            self.solved_by,
            self.solved_at,
        )
    }

    fn solved(self, by: Option<Uuid>) -> Self {
        NewChallenge {
            status: "solved",
            solved_by: by,
            solved_at: Some(t0() + Duration::hours(1)),
            ..self
        }
    }

    fn stmt(&self) -> InsertStatement {
        Query::insert()
            .into_table(Alias::new("challenges"))
            .columns(
                [
                    "id",
                    "workspace_id",
                    "slug",
                    "name",
                    "description",
                    "connection_info",
                    "external_url",
                    "category",
                    "difficulty",
                    "points",
                    "status",
                    "created_by",
                    "solved_by",
                    "solved_at",
                    "created_at",
                ]
                .map(Alias::new),
            )
            .values_panic([
                self.id.into(),
                self.workspace.into(),
                self.slug.clone().into(),
                self.name.clone().into(),
                self.description.clone().into(),
                self.connection_info.clone().into(),
                self.external_url.clone().into(),
                self.category.into(),
                self.difficulty.into(),
                self.points.into(),
                self.status.into(),
                self.created_by.into(),
                self.solved_by.into(),
                self.solved_at.into(),
                t0().into(),
            ])
            .to_owned()
    }
}

/// A value for the failure messages: a long one is shown by its length.
fn shown(value: &str) -> String {
    let chars = value.chars().count();
    if chars > 40 {
        format!("<{chars} chars>")
    } else {
        format!("{value:?}")
    }
}

fn shown_opt(value: &Option<String>) -> String {
    value.as_deref().map_or_else(|| "NULL".to_owned(), shown)
}

fn note(challenge: Uuid, kind: &str, title: &str, body: &str) -> InsertStatement {
    Query::insert()
        .into_table(Alias::new("challenge_notes"))
        .columns(["challenge_id", "kind", "title", "body"].map(Alias::new))
        .values_panic([challenge.into(), kind.into(), title.into(), body.into()])
        .to_owned()
}

/// A valid attachment, varied field by field by the cases below.
#[derive(Clone)]
struct NewAttachment {
    workspace: Uuid,
    challenge: Uuid,
    uploader: Option<Uuid>,
    filename: String,
    content_type: String,
    size: i64,
    sha256: Vec<u8>,
}

fn attachment(workspace: Uuid, challenge: Uuid) -> NewAttachment {
    NewAttachment {
        workspace,
        challenge,
        uploader: None,
        filename: "chall.tar.gz".to_owned(),
        content_type: "application/gzip".to_owned(),
        size: 1024,
        sha256: vec![0xab; 32],
    }
}

impl NewAttachment {
    fn label(&self) -> String {
        format!(
            "attachment (filename {}, content type {}, {} bytes, sha256 of {} bytes)",
            shown(&self.filename),
            shown(&self.content_type),
            self.size,
            self.sha256.len()
        )
    }

    fn named(self, filename: &str) -> Self {
        NewAttachment {
            filename: filename.to_owned(),
            ..self
        }
    }

    fn stmt(&self) -> InsertStatement {
        Query::insert()
            .into_table(Alias::new("challenge_attachments"))
            .columns(
                [
                    "workspace_id",
                    "challenge_id",
                    "uploader_id",
                    "filename",
                    "content_type",
                    "size_bytes",
                    "sha256",
                ]
                .map(Alias::new),
            )
            .values_panic([
                self.workspace.into(),
                self.challenge.into(),
                self.uploader.into(),
                self.filename.clone().into(),
                self.content_type.clone().into(),
                self.size.into(),
                self.sha256.clone().into(),
            ])
            .to_owned()
    }
}

async fn run(db: &DatabaseConnection, stmt: &InsertStatement) -> Result<(), DbErr> {
    db.execute(stmt).await.map(|_| ())
}

async fn insert_category(db: &DatabaseConnection, slug: &str) {
    db.execute(
        Query::insert()
            .into_table(Alias::new("categories"))
            .columns(["slug", "color", "display_order"].map(Alias::new))
            .values_panic([slug.into(), "ember".into(), 10.into()]),
    )
    .await
    .expect("the fixture category must insert");
}

async fn present_tables(db: &DatabaseConnection) -> Vec<&'static str> {
    let manager = SchemaManager::new(db);
    let mut present = Vec::new();
    for table in TABLES {
        if manager
            .has_table(table)
            .await
            .expect("the catalog must be readable")
        {
            present.push(table);
        }
    }
    present
}

async fn count(db: &DatabaseConnection, sql: &str, id: Uuid) -> i64 {
    db.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        [id.into()],
    ))
    .await
    .expect("the count must succeed")
    .expect("a count returns a row")
    .try_get_by_index::<i64>(0)
    .expect("a count is a bigint")
}

/// One column of one challenge, by name. `column` is a constant of this
/// file, never input.
async fn challenge_column<T: sea_orm::TryGetable>(
    db: &DatabaseConnection,
    column: &str,
    id: Uuid,
) -> T {
    db.query_one(
        Query::select()
            .column(Alias::new(column))
            .from(Alias::new("challenges"))
            .and_where(Expr::col(Alias::new("id")).eq(id)),
    )
    .await
    .expect("the lookup must succeed")
    .expect("the challenge must exist")
    .try_get_by_index::<T>(0)
    .expect("the column must decode")
}

async fn set_challenge_workspace(
    db: &DatabaseConnection,
    challenge: Uuid,
    workspace: Uuid,
) -> Result<(), DbErr> {
    db.execute(
        Query::update()
            .table(Alias::new("challenges"))
            .value(Alias::new("workspace_id"), workspace)
            .and_where(Expr::col(Alias::new("id")).eq(challenge)),
    )
    .await
    .map(|_| ())
}

/// Rows each refused by exactly one check, so that dropping that check alone
/// lets them in.
fn refused_rows(
    workspace: Uuid,
    solver: Uuid,
    parent: Uuid,
) -> Vec<(&'static str, String, InsertStatement)> {
    let c = || challenge(workspace);
    let a = || attachment(workspace, parent);
    let mut rows = vec![
        // Uppercase: proves the regex runs on `slug::text`.
        (
            "ck_challenges_slug",
            NewChallenge {
                slug: "Baby-Rop".to_owned(),
                ..c()
            },
        ),
        (
            "ck_challenges_slug",
            NewChallenge {
                slug: "bad--slug".to_owned(),
                ..c()
            },
        ),
        (
            "ck_challenges_slug",
            NewChallenge {
                slug: "-lead".to_owned(),
                ..c()
            },
        ),
        (
            "ck_challenges_slug",
            NewChallenge {
                slug: "s".repeat(81),
                ..c()
            },
        ),
        (
            "ck_challenges_name",
            NewChallenge {
                name: String::new(),
                ..c()
            },
        ),
        (
            "ck_challenges_name",
            NewChallenge {
                // Spaces only: btrim() without a second argument trims
                // nothing else, so a tab-only name passes this check.
                name: "   ".to_owned(),
                ..c()
            },
        ),
        (
            "ck_challenges_name",
            NewChallenge {
                name: "n".repeat(201),
                ..c()
            },
        ),
        (
            "ck_challenges_description_length",
            NewChallenge {
                description: Some("d".repeat(20_001)),
                ..c()
            },
        ),
        (
            "ck_challenges_connection_info_length",
            NewChallenge {
                connection_info: Some("c".repeat(2_001)),
                ..c()
            },
        ),
        (
            "ck_challenges_external_url",
            NewChallenge {
                external_url: Some("javascript:alert(1)".to_owned()),
                ..c()
            },
        ),
        (
            "ck_challenges_external_url",
            NewChallenge {
                external_url: Some("ftp://ctf.example/chall".to_owned()),
                ..c()
            },
        ),
        (
            "ck_challenges_external_url",
            NewChallenge {
                external_url: Some("HTTPS://ctf.example/".to_owned()),
                ..c()
            },
        ),
        (
            "ck_challenges_external_url",
            NewChallenge {
                external_url: Some(format!("https://{}", "a".repeat(2_041))),
                ..c()
            },
        ),
        // The abbreviations of the mock-up are not stored values.
        (
            "ck_challenges_difficulty",
            NewChallenge {
                difficulty: Some("med"),
                ..c()
            },
        ),
        (
            "ck_challenges_difficulty",
            NewChallenge {
                difficulty: Some("ins"),
                ..c()
            },
        ),
        (
            "ck_challenges_difficulty",
            NewChallenge {
                difficulty: Some("Easy"),
                ..c()
            },
        ),
        ("ck_challenges_points", NewChallenge { points: -1, ..c() }),
        (
            "ck_challenges_status",
            NewChallenge {
                status: "stuck",
                ..c()
            },
        ),
        (
            "ck_challenges_solved_at",
            NewChallenge {
                solved_at: None,
                ..c().solved(None)
            },
        ),
        (
            "ck_challenges_solved_at",
            NewChallenge {
                solved_at: Some(t0()),
                ..c()
            },
        ),
        (
            "ck_challenges_solved_by",
            NewChallenge {
                status: "in_progress",
                solved_by: Some(solver),
                ..c()
            },
        ),
    ]
    .into_iter()
    .map(|(check, row)| (check, row.label(), row.stmt()))
    .collect::<Vec<_>>();

    for (check, kind, title, body) in [
        (
            "ck_challenge_notes_kind",
            "todo",
            "Plan".to_owned(),
            String::new(),
        ),
        (
            "ck_challenge_notes_kind",
            "Analysis",
            "Plan".to_owned(),
            String::new(),
        ),
        (
            "ck_challenge_notes_title",
            "plan",
            String::new(),
            String::new(),
        ),
        (
            "ck_challenge_notes_title",
            "plan",
            "   ".to_owned(),
            String::new(),
        ),
        (
            "ck_challenge_notes_title",
            "plan",
            "t".repeat(201),
            String::new(),
        ),
        (
            "ck_challenge_notes_body_length",
            "plan",
            "Plan".to_owned(),
            "b".repeat(100_001),
        ),
    ] {
        let label = format!(
            "note (kind {kind:?}, title {}, body {})",
            shown(&title),
            shown(&body)
        );
        rows.push((check, label, note(parent, kind, &title, &body)));
    }

    let mut filenames: Vec<String> = [
        "",
        "dir/chall.bin",
        r"dir\chall.bin",
        "line\nbreak",
        "tab\there",
        "del\u{7f}",
        ".",
        "..",
        // Reads as `invoiceexe.pdf` once displayed.
        "invoice\u{202e}fdp.exe",
        "a\u{2066}b\u{2069}",
    ]
    .map(str::to_owned)
    .to_vec();
    filenames.push("f".repeat(256));
    // Each of the nine bidirectional controls on its own.
    for code in (0x202a..=0x202e).chain(0x2066..=0x2069) {
        let control = char::from_u32(code).expect("a valid code point");
        filenames.push(format!("chall{control}.bin"));
    }
    for filename in filenames {
        let row = a().named(&filename);
        rows.push(("ck_challenge_attachments_filename", row.label(), row.stmt()));
    }

    let mut content_types: Vec<String> = [
        "Application/PDF",
        "text",
        "text/html; charset=utf-8",
        "a/b/c",
    ]
    .map(str::to_owned)
    .to_vec();
    // 12 + 244 = 256 characters, one past the ceiling.
    content_types.push(format!("application/{}", "x".repeat(244)));
    for content_type in content_types {
        let row = NewAttachment {
            content_type,
            ..a()
        };
        rows.push((
            "ck_challenge_attachments_content_type",
            row.label(),
            row.stmt(),
        ));
    }
    let row = NewAttachment { size: -1, ..a() };
    rows.push(("ck_challenge_attachments_size", row.label(), row.stmt()));
    for length in [0, 31, 33] {
        let row = NewAttachment {
            sha256: vec![0xab; length],
            ..a()
        };
        rows.push(("ck_challenge_attachments_sha256", row.label(), row.stmt()));
    }
    rows
}

/// The tables appear; each check admits what it should and refuses what it
/// should, by name; `time_to_solve_secs` is computed and cannot be written;
/// a challenge holding attachments cannot change workspace while one without
/// can; deleting rows cascades or sets NULL as declared; `down()` drops the
/// six tables and `up()` applies again; and with each check dropped in turn,
/// the rows it refused go in.
#[tokio::test]
async fn the_migration_creates_the_challenge_tables_and_rolls_back() {
    in_scratch_database(|db| async move {
        migration::Migrator::up(&db, Some(position_of(MIGRATION)))
            .await
            .expect("the earlier migrations must apply");
        let owner = insert_user(&db).await;
        let solver = insert_user(&db).await;
        let workspace = insert_workspace(&db, owner).await;
        let other_workspace = insert_workspace(&db, owner).await;
        insert_category(&db, "pwn").await;
        insert_category(&db, "web").await;
        assert!(present_tables(&db).await.is_empty(), "no table yet");

        // Exactly one step: the migration under test.
        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply");
        assert_eq!(present_tables(&db).await, TABLES);
        assert_eq!(check_names(&db, "challenges").await, CHALLENGE_CHECKS);
        assert_eq!(check_names(&db, "challenge_notes").await, NOTE_CHECKS);
        assert_eq!(
            check_names(&db, "challenge_attachments").await,
            ATTACHMENT_CHECKS
        );
        // The composite key points at a UNIQUE constraint, which
        // information_schema names; behind a bare unique index it names none,
        // and the entity generator then pairs the columns wrongly.
        let target = db
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "SELECT unique_constraint_name::text FROM information_schema.referential_constraints \
                 WHERE constraint_name = 'fk_challenge_attachments_challenge'",
            ))
            .await
            .expect("the catalog query must succeed")
            .expect("the composite key must exist")
            .try_get_by_index::<Option<String>>(0)
            .expect("unique_constraint_name is nullable text");
        assert_eq!(
            target.as_deref(),
            Some("idx_challenges_unique_workspace_id_id")
        );

        // The defaults, on a challenge given only what has none.
        let minimal = Uuid::now_v7();
        db.execute(
            Query::insert()
                .into_table(Alias::new("challenges"))
                .columns(["id", "workspace_id", "slug", "name", "category"].map(Alias::new))
                .values_panic([
                    minimal.into(),
                    workspace.into(),
                    "minimal".into(),
                    "Minimal".into(),
                    "web".into(),
                ]),
        )
        .await
        .expect("a challenge with only its required columns inserts");
        assert_eq!(challenge_column::<String>(&db, "status", minimal).await, "todo");
        assert_eq!(challenge_column::<i32>(&db, "points", minimal).await, 0);
        assert_eq!(
            challenge_column::<Option<String>>(&db, "difficulty", minimal).await,
            None,
            "difficulty is nullable"
        );
        assert_eq!(
            challenge_column::<Option<i64>>(&db, "time_to_solve_secs", minimal).await,
            None,
            "an unsolved challenge has no time to solve"
        );

        // The parent of the notes and attachments below.
        let parent = challenge(workspace);
        run(&db, &parent.stmt()).await.expect("a valid challenge inserts");

        // What each check admits.
        let mut accepted: Vec<NewChallenge> = vec![
            NewChallenge {
                slug: "s".repeat(80),
                ..challenge(workspace)
            },
            NewChallenge {
                name: "é".repeat(200),
                ..challenge(workspace)
            },
            NewChallenge {
                description: Some("é".repeat(20_000)),
                ..challenge(workspace)
            },
            NewChallenge {
                connection_info: Some("é".repeat(2_000)),
                ..challenge(workspace)
            },
            NewChallenge {
                connection_info: Some("nc chall.example 1337".to_owned()),
                ..challenge(workspace)
            },
            NewChallenge {
                external_url: Some("https://ctf.example/challenges#12".to_owned()),
                ..challenge(workspace)
            },
            NewChallenge {
                external_url: Some("http://10.10.10.5:8080/".to_owned()),
                ..challenge(workspace)
            },
            NewChallenge {
                external_url: Some(format!("https://{}", "a".repeat(2_040))),
                ..challenge(workspace)
            },
            NewChallenge {
                points: 0,
                ..challenge(workspace)
            },
            NewChallenge {
                category: "web",
                ..challenge(workspace)
            },
        ];
        for difficulty in ["easy", "medium", "hard", "insane"] {
            accepted.push(NewChallenge {
                difficulty: Some(difficulty),
                ..challenge(workspace)
            });
        }
        for row in &accepted {
            run(&db, &row.stmt()).await.unwrap_or_else(|error| {
                panic!("challenge {} must be admitted: {error}", row.slug)
            });
        }

        // Every combination of status, solved_at and solved_by. Valid when
        // the status is `solved` exactly when the date is set, and a solver
        // is only named on a solved challenge.
        for status in ["todo", "in_progress", "solved", "blocked"] {
            for dated in [false, true] {
                for named in [false, true] {
                    let row = NewChallenge {
                        status,
                        solved_at: dated.then(|| t0() + Duration::hours(1)),
                        solved_by: named.then_some(solver),
                        ..challenge(workspace)
                    };
                    let mut broken = Vec::new();
                    if (status == "solved") != dated {
                        broken.push("ck_challenges_solved_at");
                    }
                    if named && status != "solved" {
                        broken.push("ck_challenges_solved_by");
                    }
                    let what = format!("status {status}, dated {dated}, named {named}");
                    match (run(&db, &row.stmt()).await, broken.as_slice()) {
                        (Ok(()), []) => {}
                        (Ok(()), _) => panic!("{what} must be refused by {broken:?}"),
                        (Err(error), []) => panic!("{what} must be admitted: {error}"),
                        (Err(error), _) => assert!(
                            broken.iter().any(|check| error.to_string().contains(check)),
                            "{what} must be refused by one of {broken:?}, got {error}"
                        ),
                    }
                }
            }
        }

        // time_to_solve_secs follows solved_at, also before created_at: an
        // import may date a solve earlier than the row.
        let solved = challenge(workspace).solved(Some(solver));
        run(&db, &solved.stmt()).await.expect("a solved challenge inserts");
        assert_eq!(
            challenge_column::<Option<i64>>(&db, "time_to_solve_secs", solved.id).await,
            Some(3_600)
        );
        let imported = NewChallenge {
            solved_at: Some(t0() - Duration::minutes(1)),
            ..challenge(workspace).solved(None)
        };
        run(&db, &imported.stmt())
            .await
            .expect("a solve dated before the row is admitted");
        assert_eq!(
            challenge_column::<Option<i64>>(&db, "time_to_solve_secs", imported.id).await,
            Some(-60)
        );
        let written = db
            .execute(
                Query::update()
                    .table(Alias::new("challenges"))
                    .value(Alias::new("time_to_solve_secs"), 1)
                    .and_where(Expr::col(Alias::new("id")).eq(solved.id)),
            )
            .await;
        assert_refused_by(written, "time_to_solve_secs", "a write to the generated column");

        // One slug per workspace, the same slug in another.
        let taken = NewChallenge {
            slug: parent.slug.clone(),
            ..challenge(workspace)
        };
        assert_refused_by(
            run(&db, &taken.stmt()).await,
            "idx_challenges_unique_slug_per_workspace",
            "a second challenge with the same slug",
        );
        run(
            &db,
            &NewChallenge {
                slug: accepted[0].slug.clone(),
                ..challenge(other_workspace)
            }
            .stmt(),
        )
        .await
        .expect("the same slug in another workspace is admitted");
        assert_refused_by(
            run(
                &db,
                &NewChallenge {
                    category: "osint",
                    ..challenge(workspace)
                }
                .stmt(),
            )
            .await,
            "fk_challenges_category",
            "an unknown category",
        );

        // What the notes and attachments admit.
        for kind in [
            "analysis",
            "plan",
            "gotcha",
            "idea",
            "finding",
            "reference",
            "other",
        ] {
            run(&db, &note(parent.id, kind, "Plan", "")).await.unwrap_or_else(|error| {
                panic!("a note of kind {kind} must be admitted: {error}")
            });
        }
        run(&db, &note(parent.id, "plan", &"é".repeat(200), &"é".repeat(100_000)))
            .await
            .expect("a note at both ceilings is admitted");
        let mut filenames: Vec<String> = [
            "chall.tar.gz",
            "archive (1).zip",
            "défi-ünïcode.bin",
            ".hidden",
            "...",
            // The neighbours of the two bidirectional ranges.
            "narrow\u{202f}space.txt",
            "before\u{2065}isolates.txt",
        ]
        .map(str::to_owned)
        .to_vec();
        filenames.push("é".repeat(255));
        for filename in filenames {
            run(&db, &attachment(workspace, parent.id).named(&filename).stmt())
                .await
                .unwrap_or_else(|error| panic!("filename {filename:?} must be admitted: {error}"));
        }
        for content_type in [
            "application/octet-stream",
            "application/x-elf",
            "image/svg+xml",
            "application/vnd.tcpdump.pcap",
        ] {
            run(
                &db,
                &NewAttachment {
                    content_type: content_type.to_owned(),
                    ..attachment(workspace, parent.id)
                }
                .stmt(),
            )
            .await
            .unwrap_or_else(|error| panic!("{content_type} must be admitted: {error}"));
        }
        run(
            &db,
            &NewAttachment {
                size: 0,
                ..attachment(workspace, parent.id)
            }
            .stmt(),
        )
        .await
        .expect("an empty file is admitted");

        // What each check refuses, by name.
        let refused = refused_rows(workspace, solver, parent.id);
        for (check, label, stmt) in &refused {
            assert_refused_by(run(&db, stmt).await, check, label);
        }

        // An attachment names its challenge's workspace, not another one.
        assert_refused_by(
            run(&db, &attachment(other_workspace, parent.id).stmt()).await,
            "fk_challenge_attachments_challenge",
            "an attachment under another workspace",
        );
        // A challenge holding attachments stays in its workspace; one without
        // any can still move, which is how far the guarantee goes.
        assert_refused_by(
            set_challenge_workspace(&db, parent.id, other_workspace).await,
            "fk_challenge_attachments_challenge",
            "moving a challenge that holds attachments",
        );
        set_challenge_workspace(&db, minimal, other_workspace)
            .await
            .expect("a challenge without attachments can still move");

        // Deleting the solver keeps the solve and forgets the solver;
        // assignments go with the account, notes and attachments stay.
        let member = insert_user(&db).await;
        let kept = challenge(workspace).solved(Some(member));
        run(&db, &NewChallenge {
            created_by: Some(member),
            ..kept.clone()
        }
        .stmt())
        .await
        .expect("the challenge inserts");
        let note_id = Uuid::now_v7();
        db.execute(
            Query::insert()
                .into_table(Alias::new("challenge_notes"))
                .columns(["id", "challenge_id", "author_id", "title"].map(Alias::new))
                .values_panic([note_id.into(), kept.id.into(), member.into(), "Plan".into()]),
        )
        .await
        .expect("the note inserts");
        run(
            &db,
            &NewAttachment {
                uploader: Some(member),
                ..attachment(workspace, kept.id)
            }
            .stmt(),
        )
        .await
        .expect("the attachment inserts");
        let tag = Uuid::now_v7();
        db.execute(
            Query::insert()
                .into_table(Alias::new("tags"))
                .columns(["id", "workspace_id", "slug"].map(Alias::new))
                .values_panic([tag.into(), workspace.into(), "heap".into()]),
        )
        .await
        .expect("the tag inserts");
        for (table, columns, values) in [
            (
                "challenge_assignments",
                ["challenge_id", "user_id"],
                [kept.id, member],
            ),
            ("challenge_tags", ["challenge_id", "tag_id"], [kept.id, tag]),
            ("challenge_note_tags", ["note_id", "tag_id"], [note_id, tag]),
        ] {
            db.execute(
                Query::insert()
                    .into_table(Alias::new(table))
                    .columns(columns.map(Alias::new))
                    .values_panic(values.map(Expr::from)),
            )
            .await
            .unwrap_or_else(|error| panic!("the {table} row must insert: {error}"));
        }

        db.execute(
            Query::delete()
                .from_table(Alias::new("users"))
                .and_where(Expr::col(Alias::new("id")).eq(member)),
        )
        .await
        .expect("an account that owns no workspace can be deleted");
        assert_eq!(challenge_column::<String>(&db, "status", kept.id).await, "solved");
        assert_eq!(
            challenge_column::<Option<Uuid>>(&db, "solved_by", kept.id).await,
            None
        );
        assert_eq!(
            challenge_column::<Option<Uuid>>(&db, "created_by", kept.id).await,
            None
        );
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM challenge_assignments WHERE challenge_id = $1",
                kept.id
            )
            .await,
            0,
            "assignments go with the account"
        );
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM challenge_notes WHERE id = $1 AND author_id IS NULL",
                note_id
            )
            .await,
            1,
            "the note stays, without its author"
        );
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM challenge_attachments \
                 WHERE challenge_id = $1 AND uploader_id IS NULL",
                kept.id
            )
            .await,
            1,
            "the attachment stays, without its uploader"
        );

        // Deleting the challenge takes everything hanging off it.
        db.execute(
            Query::delete()
                .from_table(Alias::new("challenges"))
                .and_where(Expr::col(Alias::new("id")).eq(kept.id)),
        )
        .await
        .expect("the challenge deletes");
        for (table, sql, id) in [
            (
                "challenge_notes",
                "SELECT count(*) FROM challenge_notes WHERE challenge_id = $1",
                kept.id,
            ),
            (
                "challenge_note_tags",
                "SELECT count(*) FROM challenge_note_tags WHERE note_id = $1",
                note_id,
            ),
            (
                "challenge_tags",
                "SELECT count(*) FROM challenge_tags WHERE challenge_id = $1",
                kept.id,
            ),
            (
                "challenge_attachments",
                "SELECT count(*) FROM challenge_attachments WHERE challenge_id = $1",
                kept.id,
            ),
        ] {
            assert_eq!(count(&db, sql, id).await, 0, "{table} cascades");
        }

        // Deleting a workspace takes its challenges.
        db.execute(
            Query::delete()
                .from_table(Alias::new("workspaces"))
                .and_where(Expr::col(Alias::new("id")).eq(other_workspace)),
        )
        .await
        .expect("the workspace deletes");
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM challenges WHERE workspace_id = $1",
                other_workspace
            )
            .await,
            0,
            "challenges cascade with their workspace"
        );

        migration::Migrator::down(&db, Some(1))
            .await
            .expect("down() must roll the migration back");
        assert!(present_tables(&db).await.is_empty(), "down() drops the six tables");

        migration::Migrator::up(&db, Some(1))
            .await
            .expect("the migration must apply again after down()");
        assert_eq!(present_tables(&db).await, TABLES);

        // Ablation: each check dropped alone lets in the rows it refused.
        let parent = challenge(workspace);
        run(&db, &parent.stmt()).await.expect("a valid challenge inserts");
        let refused = refused_rows(workspace, solver, parent.id);
        for check in CHALLENGE_CHECKS
            .into_iter()
            .chain(NOTE_CHECKS)
            .chain(ATTACHMENT_CHECKS)
        {
            drop_check(&db, table_of(check), check).await;
            for (_, label, stmt) in refused.iter().filter(|(by, _, _)| *by == check) {
                run(&db, stmt).await.unwrap_or_else(|error| {
                    panic!("without {check}, {label} must be admitted: {error}")
                });
            }
        }
        // And without the composite key, a challenge with attachments moves.
        let held = challenge(workspace);
        run(&db, &held.stmt()).await.expect("a valid challenge inserts");
        run(&db, &attachment(workspace, held.id).stmt())
            .await
            .expect("a valid attachment inserts");
        let elsewhere = insert_workspace(&db, owner).await;
        db.execute(
            &sea_orm::sea_query::Table::alter()
                .table(Alias::new("challenge_attachments"))
                .drop_foreign_key("fk_challenge_attachments_challenge")
                .to_owned(),
        )
        .await
        .expect("the composite key drops");
        set_challenge_workspace(&db, held.id, elsewhere)
            .await
            .expect("without the composite key the challenge moves");

        db.close().await.ok();
    })
    .await;
}
