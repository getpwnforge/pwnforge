//! `challenge_notes.revision`: the number of the version a note is at, which
//! a change has to name to replace it. A change made from an older version is
//! then refused instead of erasing what came between.
//!
//! It counts what an author writes, and nothing else: not a tag put on the
//! note, not the author going away with their account. That is why neither
//! `updated_at` nor `xmin` does the job.
//!
//! The notes already there start at 1, as new ones do: a constant default, so
//! the table is not rewritten.

use sea_orm_migration::prelude::*;

#[derive(DeriveIden)]
enum ChallengeNotes {
    Table,
    Revision,
}

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261231_090000_note_revision"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(ChallengeNotes::Table)
                    .add_column(
                        ColumnDef::new(ChallengeNotes::Revision)
                            .integer()
                            .not_null()
                            .default(1),
                    )
                    .to_owned(),
            )
            .await
    }

    /// Loses the numbers and no text. Applied again, every note is back at 1.
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(ChallengeNotes::Table)
                    .drop_column(ChallengeNotes::Revision)
                    .to_owned(),
            )
            .await
    }
}
