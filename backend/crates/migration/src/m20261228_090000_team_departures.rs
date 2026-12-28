//! `team_departures`: who left a team, or was removed from it, and when. A
//! person has a row here or in `team_members`, never in both: a departure
//! moves them here, a return moves them back. A return needs an invitation
//! issued after `left_at` (see `team_service`).
//!
//! `departed_workspace_restrictions`: the workspace restrictions they leave
//! with, an exclusion or a role no higher than their team role, applied
//! again when they return. Apart from `workspace_members`, so nobody off the
//! team holds a row there but a guest, and a guest's own row can coexist
//! with a restriction.
//!
//! `left_at` defaults to `clock_timestamp()`, not `now()`: a departure that
//! waited on a lock is dated when it happens, not when its transaction
//! began, so an invitation issued during the wait stays older than it.
//!
//! `down()` drops both tables, and with them every restriction of whoever is
//! off a team at that moment. The code that reads them has to be rolled back
//! too, and from then on leaving a team forgets the restrictions again: they
//! no longer apply to someone who returns. Nothing brings the rows back.

use sea_orm_migration::prelude::*;

#[derive(DeriveIden)]
enum TeamDepartures {
    Table,
    TeamId,
    UserId,
    LeftAt,
}

#[derive(DeriveIden)]
enum DepartedWorkspaceRestrictions {
    Table,
    WorkspaceId,
    UserId,
    TeamId,
    Role,
}

#[derive(DeriveIden)]
enum Teams {
    Table,
    Id,
}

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

/// The exclusion and every role an override can hold but Captain, which is
/// never one.
const RESTRICTION_ROLES: [&str; 4] = ["excluded", "viewer", "member", "admin"];

pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261228_090000_team_departures"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(TeamDepartures::Table)
                    .col(ColumnDef::new(TeamDepartures::TeamId).uuid().not_null())
                    .col(ColumnDef::new(TeamDepartures::UserId).uuid().not_null())
                    .col(
                        ColumnDef::new(TeamDepartures::LeftAt)
                            .timestamp_with_time_zone()
                            .not_null()
                            .default(Expr::cust("clock_timestamp()")),
                    )
                    .primary_key(
                        Index::create()
                            .col(TeamDepartures::TeamId)
                            .col(TeamDepartures::UserId),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_team_departures_team_id")
                            .from(TeamDepartures::Table, TeamDepartures::TeamId)
                            .to(Teams::Table, Teams::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_team_departures_user_id")
                            .from(TeamDepartures::Table, TeamDepartures::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // The primary key starts with the team, so it does not serve the
        // cascade that deleting an account runs.
        manager
            .create_index(
                Index::create()
                    .name("idx_team_departures_user_id")
                    .table(TeamDepartures::Table)
                    .col(TeamDepartures::UserId)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(DepartedWorkspaceRestrictions::Table)
                    .col(
                        ColumnDef::new(DepartedWorkspaceRestrictions::WorkspaceId)
                            .uuid()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(DepartedWorkspaceRestrictions::UserId)
                            .uuid()
                            .not_null(),
                    )
                    // NOT NULL is what makes the composite key below hold: a
                    // foreign key with a NULL column is not checked at all.
                    .col(
                        ColumnDef::new(DepartedWorkspaceRestrictions::TeamId)
                            .uuid()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(DepartedWorkspaceRestrictions::Role)
                            .text()
                            .not_null(),
                    )
                    .primary_key(
                        Index::create()
                            .col(DepartedWorkspaceRestrictions::WorkspaceId)
                            .col(DepartedWorkspaceRestrictions::UserId),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_departed_workspace_restrictions_workspace_id")
                            .from(
                                DepartedWorkspaceRestrictions::Table,
                                DepartedWorkspaceRestrictions::WorkspaceId,
                            )
                            .to(Workspaces::Table, Workspaces::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    // The restriction goes with the departure it came from:
                    // when the person returns, when their account is deleted,
                    // when the team is.
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_departed_workspace_restrictions_departure")
                            .from(
                                DepartedWorkspaceRestrictions::Table,
                                (
                                    DepartedWorkspaceRestrictions::TeamId,
                                    DepartedWorkspaceRestrictions::UserId,
                                ),
                            )
                            .to(
                                TeamDepartures::Table,
                                (TeamDepartures::TeamId, TeamDepartures::UserId),
                            )
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .check(Check::named(
                        "ck_departed_workspace_restrictions_role",
                        Expr::col(DepartedWorkspaceRestrictions::Role).is_in(RESTRICTION_ROLES),
                    ))
                    .to_owned(),
            )
            .await?;

        // Read at every return, and by the cascade from `team_departures`.
        manager
            .create_index(
                Index::create()
                    .name("idx_departed_workspace_restrictions_departure")
                    .table(DepartedWorkspaceRestrictions::Table)
                    .col(DepartedWorkspaceRestrictions::TeamId)
                    .col(DepartedWorkspaceRestrictions::UserId)
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // The indexes go with their tables.
        manager
            .drop_table(
                Table::drop()
                    .table(DepartedWorkspaceRestrictions::Table)
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(Table::drop().table(TeamDepartures::Table).to_owned())
            .await
    }
}
