pub mod activity;
pub mod alerts;
pub mod attachment;
pub mod auth;
pub mod challenge;
pub mod challenge_list;
pub mod contact;
pub mod error_responses;
pub mod flag;
pub mod health;
pub mod instance;
pub mod invitation;
pub mod legal;
pub mod note;
pub mod page;
pub mod person;
pub mod setup;
pub mod tag;
pub mod team;
pub mod workspace;

#[cfg(test)]
mod tests {
    /// Does not compile once one of the types has a `Debug`: what carries a
    /// password, a token, a flag, a message, a note or a file name could then be logged whole by
    /// one `?payload`.
    macro_rules! has_no_debug {
        ($($request:ty),+ $(,)?) => {$(
            const _: fn() = || {
                // With a `Debug`, both implementations apply and the compiler
                // cannot tell which `check` is meant.
                trait Ambiguous<A> {
                    fn check() {}
                }
                struct WithDebug;
                impl<T> Ambiguous<()> for T {}
                impl<T: std::fmt::Debug> Ambiguous<WithDebug> for T {}
                <$request as Ambiguous<_>>::check();
            };
        )+};
    }

    has_no_debug!(
        super::attachment::AttachmentResponse,
        super::auth::RegisterRequest,
        super::auth::LoginRequest,
        super::auth::PasswordForgotRequest,
        super::auth::PasswordResetRequest,
        super::auth::PasswordChangeRequest,
        super::auth::EmailPreviewRequest,
        super::auth::EmailVerifyRequest,
        super::auth::EmailResendRequest,
        super::challenge::SolveInput,
        super::challenge::SetFlagInput,
        super::challenge_list::ChallengeSearchInput,
        super::contact::ContactRequest,
        super::flag::RevealedFlag,
        super::invitation::InvitationTokenRequest,
        super::note::CreateNoteInput,
        super::note::UpdateNoteInput,
        super::note::NoteHead,
        super::note::NoteSummary,
        super::note::NotePage,
        super::note::NoteResponse,
        crate::flag::FlagInput,
        super::setup::SetupRequest,
        super::setup::ValidateAdminRequest,
        super::team::JoinTeamRequest,
    );
}
