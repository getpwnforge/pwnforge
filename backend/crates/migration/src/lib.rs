// crates/migration/src/lib.rs
pub use sea_orm_migration::prelude::*;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20260808_173047_auth::Migration),
            Box::new(m20260818_160804_instance_settings::Migration),
            Box::new(m20260911_141751_teams::Migration),
            Box::new(m20260917_163621_workspaces::Migration),
            Box::new(m20260922_101500_avatar_version::Migration),
            Box::new(m20260922_143000_drop_avatar_url::Migration),
            Box::new(m20261008_090000_workspaces_enum_checks::Migration),
            Box::new(m20261008_120000_personal_team_captains::Migration),
            Box::new(m20261012_090000_workspaces_exclusive_ownership::Migration),
            Box::new(m20261012_120000_teams_single_captain::Migration),
            Box::new(m20261014_090000_drop_personal_teams::Migration),
            Box::new(m20261014_120000_team_invitations_expire::Migration),
            Box::new(m20261014_121000_members_invited_by::Migration),
            Box::new(m20261014_122000_targeted_workspace_invitations::Migration),
            Box::new(m20261102_090000_team_settings::Migration),
            Box::new(m20261110_215222_workspace_event_url::Migration),
            Box::new(m20261114_090000_object_purge_queue::Migration),
            Box::new(m20261124_090000_taxonomy_checks::Migration),
            Box::new(m20261124_091000_challenges::Migration),
            Box::new(m20261124_092000_activity_log::Migration),
            Box::new(m20261124_093000_workspace_key_salt::Migration),
            Box::new(m20261228_090000_team_departures::Migration),
            Box::new(m20261229_090000_verified_address_unique::Migration),
            Box::new(m20261229_180000_tag_characters_and_events::Migration),
            Box::new(m20261231_090000_note_revision::Migration),
            Box::new(m20261231_091000_note_deleted_event::Migration),
            Box::new(m20270102_090000_flag_reveals::Migration),
            Box::new(m20270103_090000_purge_queue_reservation::Migration),
            Box::new(m20270103_091000_attachment_deleted_event::Migration),
            Box::new(m20270104_090000_challenge_search_text::Migration),
            Box::new(m20270104_091000_activity_log_challenge_id::Migration),
            Box::new(m20270105_090000_drop_activity_log_target_index::Migration),
        ]
    }
}
mod m20260808_173047_auth;
mod m20260818_160804_instance_settings;
mod m20260911_141751_teams;
mod m20260917_163621_workspaces;
mod m20260922_101500_avatar_version;
mod m20260922_143000_drop_avatar_url;
mod m20261008_090000_workspaces_enum_checks;
mod m20261008_120000_personal_team_captains;
mod m20261012_090000_workspaces_exclusive_ownership;
mod m20261012_120000_teams_single_captain;
mod m20261014_090000_drop_personal_teams;
mod m20261014_120000_team_invitations_expire;
mod m20261014_121000_members_invited_by;
mod m20261014_122000_targeted_workspace_invitations;
mod m20261102_090000_team_settings;
mod m20261110_215222_workspace_event_url;
mod m20261114_090000_object_purge_queue;
mod m20261124_090000_taxonomy_checks;
mod m20261124_091000_challenges;
mod m20261124_092000_activity_log;
mod m20261124_093000_workspace_key_salt;
mod m20261228_090000_team_departures;
mod m20261229_090000_verified_address_unique;
mod m20261229_180000_tag_characters_and_events;
mod m20261231_090000_note_revision;
mod m20261231_091000_note_deleted_event;
mod m20270102_090000_flag_reveals;
mod m20270103_090000_purge_queue_reservation;
mod m20270103_091000_attachment_deleted_event;
mod m20270104_090000_challenge_search_text;
mod m20270104_091000_activity_log_challenge_id;
mod m20270105_090000_drop_activity_log_target_index;
