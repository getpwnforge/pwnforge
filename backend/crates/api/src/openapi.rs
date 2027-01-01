// crates/api/src/openapi.rs
//
// Central aggregation point for the OpenAPI spec. Every annotated handler
// must be listed in `paths(...)` and every DTO it references in
// `components(schemas(...))`. An omission does not break the build: the route
// is simply absent from the generated spec, silently.

use utoipa::{
    Modify, OpenApi,
    openapi::security::{ApiKey, ApiKeyValue, SecurityScheme},
};

/// Declares the two session cookies. They are separate schemes on purpose:
/// the access token is sent on every request, while the refresh token is
/// scoped to /api/v1/auth and only reaches the refresh and logout routes.
///
// Both are consumed through macro-generated code and, for ApiDoc, only from
// the export test behind #[cfg(test)]. Neither is constructed on the binary's
// own code path, which is what the dead-code lint looks at.
#[allow(dead_code)]
struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        if let Some(components) = openapi.components.as_mut() {
            components.add_security_scheme(
                "access_token",
                SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new("access_token"))),
            );
            components.add_security_scheme(
                "refresh_token",
                SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new("refresh_token"))),
            );
        }
    }
}

#[allow(dead_code)]
#[derive(OpenApi)]
#[openapi(
    paths(
        crate::routes::auth::register,
        crate::routes::auth::login,
        crate::routes::auth::refresh,
        crate::routes::auth::logout,
        crate::routes::auth::me,
        crate::routes::auth::password_forgot,
        crate::routes::auth::password_reset,
        crate::routes::auth::password_change,
        crate::routes::auth::email_verify,
        crate::routes::auth::email_preview,
        crate::routes::auth::email_resend,
        crate::routes::setup::status,
        crate::routes::setup::email_config,
        crate::routes::setup::test_email,
        crate::routes::setup::validate_admin,
        crate::routes::setup::complete,
        crate::routes::legal::status,
        crate::routes::legal::accept,
        crate::routes::legal::versions,
        crate::routes::alerts::active,
        crate::routes::contact::submit,
        crate::routes::instance::public_config,
        crate::routes::health::health,
        crate::routes::teams::list_teams,
        crate::routes::teams::create_team,
        crate::routes::teams::get_team,
        crate::routes::teams::update_team,
        crate::routes::teams::delete_team,
        crate::routes::teams::list_members,
        crate::routes::teams::change_member_role,
        crate::routes::teams::remove_member,
        crate::routes::teams::transfer_captaincy,
        crate::routes::teams::list_invitations,
        crate::routes::teams::create_invitation,
        crate::routes::teams::revoke_invitation,
        crate::routes::teams::accept_invitation_by_token,
        crate::routes::teams::list_pending_invitations,
        crate::routes::teams::accept_invitation_by_id,
        crate::routes::teams::reject_invitation_by_id,
        crate::routes::teams::preview_invitation,
        crate::routes::attachments::upload_attachment,
        crate::routes::attachments::download_attachment,
        crate::routes::attachments::list_attachments,
        crate::routes::attachments::delete_attachment,
        crate::routes::attachments::workspace_storage,
        crate::routes::challenges::list_categories,
        crate::routes::challenges::create_challenge,
        crate::routes::challenges::get_challenge,
        crate::routes::challenges::search_challenges,
        crate::routes::challenges::update_challenge,
        crate::routes::challenges::delete_challenge,
        crate::routes::challenges::set_status,
        crate::routes::challenges::assign,
        crate::routes::challenges::unassign,
        crate::routes::challenges::set_challenge_tags,
        crate::routes::challenges::get_history,
        crate::routes::flags::solve,
        crate::routes::flags::unsolve,
        crate::routes::flags::set_flag,
        crate::routes::flags::reveal_flag,
        crate::routes::flags::list_reveals,
        crate::routes::notes::list_notes,
        crate::routes::notes::create_note,
        crate::routes::notes::get_note,
        crate::routes::notes::update_note,
        crate::routes::notes::delete_note,
        crate::routes::notes::set_note_tags,
        crate::routes::tags::list_tags,
        crate::routes::tags::create_tag,
        crate::routes::tags::rename_tag,
        crate::routes::tags::delete_tag,
        crate::routes::avatars::read_avatar,
        crate::routes::avatars::upload_avatar,
        crate::routes::avatars::delete_avatar,
        crate::routes::workspaces::list_workspaces,
        crate::routes::workspaces::create_workspace,
        crate::routes::workspaces::get_workspace,
        crate::routes::workspaces::update_workspace,
        crate::routes::workspaces::delete_workspace,
        crate::routes::workspaces::archive_workspace,
        crate::routes::workspaces::unarchive_workspace,
        crate::routes::workspaces::add_favorite,
        crate::routes::workspaces::remove_favorite,
        crate::routes::workspaces::list_members,
        crate::routes::workspace_members::list_exclusions,
        crate::routes::workspace_members::set_role,
        crate::routes::workspace_members::clear_role_override,
        crate::routes::workspace_members::exclude,
        crate::routes::workspace_members::lift_exclusion,
        crate::routes::workspace_members::remove_guest,
        crate::routes::workspace_members::leave,
        crate::routes::workspace_invitations::create_invitation,
        crate::routes::workspace_invitations::list_invitations,
        crate::routes::workspace_invitations::cancel_invitation,
        crate::routes::workspace_invitations::list_pending_invitations,
        crate::routes::workspace_invitations::preview_invitation,
        crate::routes::workspace_invitations::accept_invitation_by_token,
        crate::routes::workspace_invitations::accept_invitation_by_id,
        crate::routes::workspace_invitations::reject_invitation_by_id,
    ),
    components(schemas(
        domain::dto::auth::RegisterRequest,
        domain::dto::auth::LoginRequest,
        domain::dto::auth::UserResponse,
        domain::dto::auth::PasswordForgotRequest,
        domain::dto::auth::PasswordResetRequest,
        domain::dto::auth::PasswordChangeRequest,
        domain::dto::auth::EmailPreviewRequest,
        domain::dto::auth::EmailPreviewResponse,
        domain::dto::auth::PendingAccount,
        domain::dto::auth::EmailVerifyRequest,
        domain::dto::auth::EmailResendRequest,
        domain::dto::setup::SetupStatusResponse,
        domain::dto::setup::EmailConfigResponse,
        domain::dto::setup::TestEmailRequest,
        domain::dto::setup::ValidateAdminRequest,
        domain::dto::setup::SetupRequest,
        domain::dto::legal::LegalAcceptanceInput,
        domain::dto::legal::LegalVersionsDto,
        domain::dto::legal::LegalStatusDto,
        domain::dto::legal::LegalState,
        domain::dto::alerts::PublicAlertResponse,
        domain::dto::contact::ContactRequest,
        domain::dto::instance::PublicInstanceConfig,
        domain::dto::health::HealthResponse,
        domain::types::ContactCategory,
        domain::dto::team::TeamRole,
        domain::types::AccentColor,
        domain::dto::team::CreateTeamRequest,
        domain::dto::team::TeamPatch,
        domain::dto::team::TeamResponse,
        domain::dto::team::TeamSummary,
        domain::dto::team::TeamMemberResponse,
        domain::dto::team::ChangeMemberRoleRequest,
        domain::dto::team::TransferCaptaincyRequest,
        domain::dto::team::CreateInvitationRequest,
        domain::dto::team::TeamInvitationResponse,
        domain::dto::team::JoinTeamRequest,
        domain::dto::team::TeamInvitationPreview,
        domain::dto::team::TeamLinkResponse,
        domain::dto::team::CreatedTeamInvitation,
        domain::dto::invitation::InvitationTokenRequest,
        domain::dto::invitation::InvitationTarget,
        domain::dto::workspace::Membership,
        domain::dto::workspace::WorkspaceType,
        domain::dto::workspace::WorkspaceMode,
        domain::dto::workspace::Platform,
        domain::dto::workspace::WriteupVisibility,
        domain::dto::workspace::CreateWorkspaceInput,
        domain::dto::workspace::UpdateWorkspaceInput,
        domain::dto::workspace::WorkspaceSummary,
        domain::dto::workspace::WorkspaceResponse,
        domain::dto::workspace::EffectiveMember,
        domain::dto::workspace::RoleSource,
        domain::dto::workspace::ExcludedMember,
        domain::dto::workspace::WorkspaceRole,
        domain::dto::workspace::SetMemberRoleRequest,
        domain::dto::workspace::GuestRole,
        domain::dto::workspace::CreateWorkspaceInvitationRequest,
        domain::dto::workspace::InvitationStatus,
        domain::dto::workspace::CancelReason,
        domain::dto::workspace::WorkspaceInvitationResponse,
        domain::dto::workspace::WorkspaceInvitationPreview,
        domain::dto::challenge::CategoryResponse,
        domain::dto::challenge::CreateChallengeInput,
        domain::dto::challenge::UpdateChallengeInput,
        domain::dto::challenge::SetStatusInput,
        domain::dto::challenge::ChallengeResponse,
        domain::dto::challenge_list::ChallengeSearchInput,
        domain::dto::challenge_list::DifficultyFilter,
        domain::dto::challenge_list::ChallengeSort,
        domain::dto::challenge_list::SortOrder,
        domain::dto::challenge_list::ChallengePage,
        domain::dto::challenge_list::ChallengeSummary,
        domain::dto::challenge_list::CategoryCounts,
        domain::dto::challenge_list::ChallengeCounts,
        domain::dto::activity::ChallengeHistoryPage,
        domain::dto::activity::ChallengeActivity,
        domain::dto::activity::ChallengeEvent,
        domain::dto::activity::ChallengeField,
        domain::dto::challenge::SolveInput,
        domain::dto::challenge::SetFlagInput,
        domain::dto::flag::RevealedFlag,
        domain::dto::flag::FlagRevealPage,
        domain::dto::flag::FlagRevealResponse,
        domain::dto::flag::RevealedChallenge,
        domain::dto::note::NoteKind,
        domain::dto::note::CreateNoteInput,
        domain::dto::note::UpdateNoteInput,
        domain::dto::note::NoteSummary,
        domain::dto::note::NotePage,
        domain::dto::note::NoteResponse,
        domain::dto::attachment::StorageResponse,
        domain::dto::tag::TagInput,
        domain::dto::tag::SetTagsInput,
        domain::dto::tag::TagResponse,
        domain::dto::error_responses::SimpleErrorResponse,
        domain::dto::error_responses::UnprocessableErrorResponse,
        domain::dto::error_responses::RateLimitedErrorResponse,
        domain::dto::error_responses::EmailNotVerifiedErrorResponse,
        domain::dto::error_responses::LegalVersionStaleErrorResponse,
    )),
    modifiers(&SecurityAddon),
    tags(
        (name = "Auth", description = "Authentication and session management"),
        (name = "Setup", description = "First-run instance setup wizard"),
        (name = "Legal", description = "Legal document versions and acceptance"),
        (name = "Alerts", description = "Instance-wide alert banners"),
        (name = "Contact", description = "Public contact form"),
        (name = "Instance", description = "Public instance configuration"),
        (name = "Health", description = "Service health probe"),
        (name = "Teams", description = "Team management: membership, roles, and invitations"),
        (name = "Challenges", description = "Challenges of a workspace: status, assignees, tags"),
        (name = "Flags", description = "Solving a challenge, and the flag kept with the solve"),
        (name = "Notes", description = "Notes written on a challenge"),
        (name = "Attachments", description = "Files attached to a challenge"),
        (name = "Tags", description = "Tags of a workspace, and the system ones"),
        (name = "Workspaces", description = "Workspaces: access, settings, archiving, favourites, members and guest invitations"),
    ),
    info(
        title = "PwnForge API",
        version = "0.1.0",
        description = "Reference documentation for the PwnForge API.",
        license(name = "AGPL-3.0", url = "https://www.gnu.org/licenses/agpl-3.0.html")
    ),
    servers(
        (url = "https://pwnforge.app", description = "Cloud instance"),
        (url = "http://localhost:3000", description = "Local development"),
    )
)]
pub struct ApiDoc;

#[cfg(test)]
mod tests {
    use super::*;

    /// Every operation has its own `operationId`, as OpenAPI requires.
    ///
    /// utoipa names an operation after its handler unless told otherwise, and
    /// the team and workspace routes share handler names (`list_members`,
    /// `create_invitation`, ...). Two operations with one id break the
    /// frontend types generated from the spec: openapi-typescript keys its
    /// `operations` interface by id, and the duplicate keys fail `tsc`.
    #[test]
    fn operation_ids_are_unique() {
        let spec = serde_json::to_value(ApiDoc::openapi()).expect("the spec must serialize");
        let mut seen = std::collections::BTreeMap::new();

        for (path, item) in spec["paths"].as_object().expect("the spec must have paths") {
            for (method, operation) in item.as_object().expect("a path item is an object") {
                let Some(id) = operation.get("operationId").and_then(|id| id.as_str()) else {
                    continue;
                };
                let route = format!("{} {path}", method.to_uppercase());
                if let Some(first) = seen.insert(id.to_owned(), route.clone()) {
                    panic!("operationId {id:?} is used by {first} and {route}");
                }
            }
        }
    }

    /// Not a real test: writes the spec to disk on demand.
    /// Run with: cargo test -p api openapi::tests::export -- --ignored
    #[test]
    #[ignore]
    fn export() {
        let spec = ApiDoc::openapi()
            .to_pretty_json()
            .expect("failed to serialize OpenAPI spec");
        std::fs::write("../../openapi.json", spec).expect("failed to write openapi.json");
    }
}
