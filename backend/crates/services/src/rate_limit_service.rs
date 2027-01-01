// crates/services/src/rate_limit_service.rs
use crate::redis_link::RedisLink;
use crate::token_service::hash_opaque_token;
use redis::{ExistenceCheck, SetExpiry, SetOptions};
use std::net::{IpAddr, Ipv6Addr};
use uuid::Uuid;

// The per-IP limits below have a team in mind, thirty people in one room behind
// one IPv4 address, who all register, verify their address and sign in within
// the hour. That room gets a hash slot in time too: see `work_slots`.

// --- Register ---
const REGISTER_IP_LIMIT: isize = 30;
const REGISTER_WINDOW_SECS: i64 = 60 * 60;

// --- Login ---
const LOGIN_IP_LIMIT: isize = 60;
const LOGIN_DEVICE_LIMIT: isize = 10;
const LOGIN_NETWORK_LIMIT: isize = 10;
const LOGIN_WINDOW_SECS: i64 = 15 * 60;
// One identifier, from everywhere: what bounds a search spread over many
// networks. Anyone can fill it, which is why a known device does not depend
// on it.
const LOGIN_IDENTIFIER_LIMIT: isize = 50;
const LOGIN_IDENTIFIER_WINDOW_SECS: i64 = 60 * 60;

// --- Password reset request ---
// Lower and longer than login: every request that gets through sends a mail to
// an address the caller does not have to prove they own.
const FORGOT_EMAIL_LIMIT: isize = 3;
const FORGOT_IP_LIMIT: isize = 10;
const FORGOT_WINDOW_SECS: i64 = 60 * 60;

// --- Password reset submission ---
// Only bounds the Argon2 cost an unauthenticated caller can trigger: the token
// itself is 256 bits, so this is not what stops a brute force.
const RESET_IP_LIMIT: isize = 20;
const RESET_WINDOW_SECS: i64 = 60 * 60;

// --- Verification email resend ---
// Two windows on the account: a short one so the button cannot be hammered, a
// long one so the volume stays bounded. On the account and not on the token
// asking, or each new token would come with fresh ones.
const RESEND_BURST_LIMIT: isize = 1;
const RESEND_BURST_WINDOW_SECS: i64 = 60;
const RESEND_HOURLY_LIMIT: isize = 5;
const RESEND_HOURLY_WINDOW_SECS: i64 = 60 * 60;
// And one per IP, checked first: it bounds the lookups of made-up tokens.
const RESEND_IP_LIMIT: isize = 20;
const RESEND_IP_WINDOW_SECS: i64 = 60 * 60;

// --- Email verification ---
// Bounds the lookups an unauthenticated caller can trigger: the token is
// 256 bits, so this is not what stops a guess.
const VERIFY_IP_LIMIT: isize = 60;
const VERIFY_IP_WINDOW_SECS: i64 = 60 * 60;

// --- Password change ---
// Per account: every attempt runs Argon2 on the current password, so an
// unmetered route is a CPU sink for any signed-in account.
const PASSWORD_CHANGE_USER_LIMIT: isize = 10;
const PASSWORD_CHANGE_WINDOW_SECS: i64 = 60 * 60;

// --- Setup ---
// The setup wizard is a single endpoint that creates the first administrator and instance settings.
const SETUP_IP_LIMIT: isize = 5;
const SETUP_WINDOW_SECS: i64 = 60 * 60;
const SETUP_TEST_EMAIL_IP_LIMIT: isize = 5;
const SETUP_TEST_EMAIL_WINDOW_SECS: i64 = 60 * 60;
// Roomier than the completion limit: this call creates nothing, and an operator
// picking a password the breach corpus keeps rejecting will legitimately hit it
// several times in a row. Still bounded - every request reaches out to HIBP.
const SETUP_VALIDATE_IP_LIMIT: isize = 30;
const SETUP_VALIDATE_WINDOW_SECS: i64 = 60 * 60;

// --- Contact form ---
const CONTACT_IP_LIMIT: isize = 3;
const CONTACT_WINDOW_SECS: i64 = 60 * 60;

// --- Avatar upload ---
// Two windows on the same user, for two different abuses.
//
// The per-user hourly window bounds storage: every accepted upload writes two
// objects and best-effort deletes two more, so an unbounded one is a way to
// fill someone else's bucket and their bill.
//
// The burst window bounds CPU, which is the one that actually matters here.
// An avatar upload is the only authenticated route that hands attacker-chosen
// bytes to an image decoder, and a decode is orders of magnitude more
// expensive than the request that carried it. Ten a minute is well past what a
// person adjusting their profile picture does and well under what it takes to
// occupy the blocking pool.
//
// Keyed on the user, not the IP: the route is authenticated, so the account is
// the stable identifier and an attacker rotating IPs gains nothing. An IP
// window would also punish a whole NAT for one account.
const AVATAR_UPLOAD_BURST_LIMIT: isize = 10;
const AVATAR_UPLOAD_BURST_WINDOW_SECS: i64 = 60;
const AVATAR_UPLOAD_HOURLY_LIMIT: isize = 30;
const AVATAR_UPLOAD_HOURLY_WINDOW_SECS: i64 = 60 * 60;

// --- Attachment uploads ---
// The quotas bound what stays and the transfer slots what is under way: this
// bounds what goes through, since an account may delete its files and send
// others. Per account, as for the avatars.
const ATTACHMENT_UPLOAD_LIMIT: isize = 60;
const ATTACHMENT_UPLOAD_WINDOW_SECS: i64 = 60 * 60;

// --- Workspace creation ---
// The quotas bound what stays: this bounds what goes through, since an account
// may delete its workspaces and create others. Per account.
const WORKSPACE_CREATION_LIMIT: isize = 20;
const WORKSPACE_CREATION_WINDOW_SECS: i64 = 60 * 60;

// Per account, as above, and each under the quota of what holds them. A list
// of challenges typed in at the start of an event, or tags and notes written
// all day, stay far below.
const CHALLENGE_CREATION_LIMIT: isize = 300;
const TAG_CREATION_LIMIT: isize = 100;
const NOTE_CREATION_LIMIT: isize = 200;
const CONTENT_CREATION_WINDOW_SECS: i64 = 60 * 60;

// A flag read in clear, per account. Enough to go through a finished event by
// hand; a session stolen for a minute does not leave with all of them.
const FLAG_REVEAL_BURST_LIMIT: isize = 30;
const FLAG_REVEAL_BURST_WINDOW_SECS: i64 = 60;
const FLAG_REVEAL_HOURLY_LIMIT: isize = 200;
const FLAG_REVEAL_HOURLY_WINDOW_SECS: i64 = 60 * 60;

// A search among challenges, per account. It reads every description of the
// workspace, seconds of the database at worst: enough for someone who types,
// not for a script that keeps it busy.
const CHALLENGE_SEARCH_LIMIT: isize = 60;
const CHALLENGE_SEARCH_WINDOW_SECS: i64 = 60;

// Every write under a workspace, whatever it is and in whichever workspace.
// Each one adds a line to a feed that nothing else bounds: a status switched
// back and forth creates nothing a quota could count.
const WORKSPACE_WRITE_BURST_LIMIT: isize = 120;
const WORKSPACE_WRITE_BURST_WINDOW_SECS: i64 = 60;
const WORKSPACE_WRITE_HOURLY_LIMIT: isize = 2_000;
const WORKSPACE_WRITE_HOURLY_WINDOW_SECS: i64 = 60 * 60;

// --- Targeted invitations (teams and workspaces) ---
// Two windows per flow: one on the author, so one account cannot spray
// invitations, one on the team or the workspace, so several of its members
// together cannot either. The email path is tighter than the username path:
// each invitation there mails an address nobody had to prove they own.
//
// One set of keys per flow (team by username, team by email, workspace by
// username, workspace by email): a burst on one never eats another's budget.
const INVITE_BY_USERNAME_AUTHOR_LIMIT: isize = 20;
const INVITE_BY_USERNAME_SCOPE_LIMIT: isize = 50;
const INVITE_BY_EMAIL_AUTHOR_LIMIT: isize = 10;
const INVITE_BY_EMAIL_SCOPE_LIMIT: isize = 30;
const INVITE_WINDOW_SECS: i64 = 60 * 60;

// --- Session refresh ---
// A browser refreshes once per quarter of an hour and per session. The IP
// window leaves room for fifty people behind one address with a dozen
// sessions each; the account's, for sixty browsers signed in to one account.
const REFRESH_IP_LIMIT: isize = 600;
const REFRESH_USER_LIMIT: isize = 60;
const REFRESH_WINDOW_SECS: i64 = 15 * 60;

// --- Unsolicited mail to one address ---
// Mail an address receives because someone else named it: an invitation,
// from any team or workspace, or a notice that someone tried to register
// with it. One budget for all of them, whoever sends them: the bound that
// stops anyone from flooding one inbox, however the address is written (see
// `mailbox`). Past it the request is answered as usual, only its mail is not
// sent.
const UNSOLICITED_MAIL_ADDRESS_LIMIT: isize = 3;
const UNSOLICITED_MAIL_ADDRESS_WINDOW_SECS: i64 = 24 * 60 * 60;

// --- Sign-up mail to one address ---
// The verification link of a new account, a notice that the address already
// has one, a link asked for again after a sign-in: anyone can cause them for any
// address. Counted apart from the invitations, so that neither uses up the
// other's.
const SIGNUP_MAIL_ADDRESS_LIMIT: isize = 5;
const SIGNUP_MAIL_ADDRESS_WINDOW_SECS: i64 = 24 * 60 * 60;

// --- Contact confirmation to one address ---
// Unsolicited too, since nothing says the visitor typed their own address, but
// counted apart: a few messages in someone's name must not cost them their
// invitations, nor the reverse. An inbox can get these on top of the above.
const CONTACT_CONFIRMATION_ADDRESS_LIMIT: isize = 2;
const CONTACT_CONFIRMATION_ADDRESS_WINDOW_SECS: i64 = 24 * 60 * 60;

pub enum RateLimitDecision {
    Allowed,
    Limited { retry_after_secs: u64 },
}

/// Registration attempts, keyed on IP only: there is no stable identifier
/// before the account exists. Tighter than login, over a longer window, since
/// each one that gets through creates an account and sends a mail; still wide
/// enough for a team that signs up together from one address.
pub async fn check_register_attempt(
    redis: &mut RedisLink,
    ip: IpAddr,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &register_ip_key(ip),
        REGISTER_IP_LIMIT,
        REGISTER_WINDOW_SECS,
    )
    .await
}

/// Login, per IP: every attempt counts. A known device's go on past it.
pub async fn check_login_ip(
    redis: &mut RedisLink,
    ip: IpAddr,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(redis, &login_ip_key(ip), LOGIN_IP_LIMIT, LOGIN_WINDOW_SECS).await
}

/// Login, per known device: ten attempts that no other window refuses. Keyed on
/// the device's random number, not on its account: whoever steals a cookie
/// spends that device's share, not the ones the owner has elsewhere.
///
/// Every attempt counts, whatever identifier it names, and a success is not
/// given back: past the IP window, nothing else bounds the Argon2 an account's
/// owner can ask for. Once it is full the cookie is ignored, and the sign-in
/// goes through the ordinary windows.
pub async fn check_login_device(
    redis: &mut RedisLink,
    device: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &login_device_key(device),
        LOGIN_DEVICE_LIMIT,
        LOGIN_WINDOW_SECS,
    )
    .await
}

/// Gives back an attempt `check_login_device` counted, when no password was
/// looked at.
pub async fn release_login_device(
    redis: &mut RedisLink,
    device: Uuid,
) -> Result<(), redis::RedisError> {
    release(redis, &[login_device_key(device)]).await
}

/// A sign-in counted before its password is checked. Kept on a wrong
/// password, given back (`release_login`) on anything else.
pub struct LoginReservation {
    keys: [String; 2],
}

pub enum LoginAttempt {
    Reserved(LoginReservation),
    Limited { retry_after_secs: u64 },
}

/// Counts a sign-in on two windows at once: this identifier from this network,
/// and this identifier from anywhere.
///
/// - **Before the password, not after**: attempts sent together would
///   otherwise all read the count of the first.
/// - **Both or neither**: a network already blocked would otherwise go on
///   filling the window everyone shares, and be enough on its own to close it.
/// - **Never cleared.** A success gives its own attempt back and nothing else:
///   clearing the window told whoever was filling it that someone had just
///   signed in, so that the identifier has an account.
///
/// Keyed on the submitted identifier, not on the account: a username and an
/// address of one account are two counts, since a shared one would say which
/// address goes with which name.
pub async fn reserve_login(
    redis: &mut RedisLink,
    identifier: &str,
    ip: IpAddr,
) -> Result<LoginAttempt, redis::RedisError> {
    let keys = [
        login_network_key(identifier, ip),
        login_identifier_key(identifier),
    ];
    let (limited, retry_after_secs): (bool, u64) = redis::Script::new(RESERVE)
        .key(&keys)
        .arg(LOGIN_NETWORK_LIMIT)
        .arg(LOGIN_WINDOW_SECS)
        .arg(LOGIN_IDENTIFIER_LIMIT)
        .arg(LOGIN_IDENTIFIER_WINDOW_SECS)
        .invoke_async(redis)
        .await?;
    Ok(if limited {
        LoginAttempt::Limited { retry_after_secs }
    } else {
        LoginAttempt::Reserved(LoginReservation { keys })
    })
}

/// Gives a reservation back.
pub async fn release_login(
    redis: &mut RedisLink,
    reservation: &LoginReservation,
) -> Result<(), redis::RedisError> {
    release(redis, &reservation.keys).await
}

/// `KEYS` are windows, `ARGV` the limit and the length of each. Refuses with
/// the delay of the first full one, having counted nothing.
const RESERVE: &str = r"
for i = 1, #KEYS do
  if tonumber(redis.call('GET', KEYS[i]) or '0') >= tonumber(ARGV[2 * i - 1]) then
    return {1, math.max(redis.call('TTL', KEYS[i]), 1)}
  end
end
for i = 1, #KEYS do
  if redis.call('INCR', KEYS[i]) == 1 then
    redis.call('EXPIRE', KEYS[i], ARGV[2 * i])
  end
end
return {0, 0}
";

/// Never below zero, and never a key without an end: a window that closed
/// meanwhile has nothing to give back.
const RELEASE: &str = r"
for i = 1, #KEYS do
  if tonumber(redis.call('GET', KEYS[i]) or '0') > 0 then
    redis.call('DECR', KEYS[i])
  end
end
return 0
";

async fn release(redis: &mut RedisLink, keys: &[String]) -> Result<(), redis::RedisError> {
    let _: i64 = redis::Script::new(RELEASE)
        .key(keys)
        .invoke_async(redis)
        .await?;
    Ok(())
}

/// Session refresh, per IP: checked before the token is looked up.
pub async fn check_refresh_ip(
    redis: &mut RedisLink,
    ip: IpAddr,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &refresh_ip_key(ip),
        REFRESH_IP_LIMIT,
        REFRESH_WINDOW_SECS,
    )
    .await
}

/// Session refresh, per account: only for a live token, so nobody without
/// one can spend another account's share.
pub async fn check_refresh_user(
    redis: &mut RedisLink,
    user_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &refresh_user_key(user_id),
        REFRESH_USER_LIMIT,
        REFRESH_WINDOW_SECS,
    )
    .await
}

/// Password reset requests, per IP: checked first, on every request.
///
/// The caller must treat a Redis failure as a refusal rather than swallowing
/// it, here and for the address window: unlike login, there is no password
/// check underneath this endpoint, so failing open turns it into a free
/// mailer aimed at arbitrary addresses.
pub async fn check_password_forgot_ip(
    redis: &mut RedisLink,
    ip: IpAddr,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &forgot_ip_key(ip),
        FORGOT_IP_LIMIT,
        FORGOT_WINDOW_SECS,
    )
    .await
}

/// Password reset requests, per address: checked after Turnstile, so a
/// request that fails it does not spend the share of the address it names.
/// Before, three requests without a challenge kept anyone from resetting the
/// password of an address they knew.
pub async fn check_password_forgot_email(
    redis: &mut RedisLink,
    email: &str,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &forgot_email_key(email),
        FORGOT_EMAIL_LIMIT,
        FORGOT_WINDOW_SECS,
    )
    .await
}

pub async fn check_password_reset(
    redis: &mut RedisLink,
    ip: IpAddr,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(redis, &reset_ip_key(ip), RESET_IP_LIMIT, RESET_WINDOW_SECS).await
}

/// Verification resend, per IP, checked before the token is looked up.
pub async fn check_email_resend_ip(
    redis: &mut RedisLink,
    ip: IpAddr,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &email_resend_ip_key(ip),
        RESEND_IP_LIMIT,
        RESEND_IP_WINDOW_SECS,
    )
    .await
}

/// Email verification, per IP.
pub async fn check_email_verify_ip(
    redis: &mut RedisLink,
    ip: IpAddr,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &email_verify_ip_key(ip),
        VERIFY_IP_LIMIT,
        VERIFY_IP_WINDOW_SECS,
    )
    .await
}

/// Password change, per account. The caller fails closed, as for the avatar
/// upload: any account can reach the route, and each attempt is an Argon2
/// verification.
pub async fn check_password_change(
    redis: &mut RedisLink,
    user_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &password_change_key(user_id),
        PASSWORD_CHANGE_USER_LIMIT,
        PASSWORD_CHANGE_WINDOW_SECS,
    )
    .await
}

/// Another verification link for one account, whatever token asked for it. The
/// short window first: a request it refuses does not count in the long one.
pub async fn check_email_resend(
    redis: &mut RedisLink,
    user_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    let burst = check_window(
        redis,
        &email_resend_burst_key(user_id),
        RESEND_BURST_LIMIT,
        RESEND_BURST_WINDOW_SECS,
    )
    .await?;
    if matches!(burst, RateLimitDecision::Limited { .. }) {
        return Ok(burst);
    }

    check_window(
        redis,
        &email_resend_key(user_id),
        RESEND_HOURLY_LIMIT,
        RESEND_HOURLY_WINDOW_SECS,
    )
    .await
}

pub async fn check_setup_attempt(
    redis: &mut RedisLink,
    ip: IpAddr,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(redis, &setup_ip_key(ip), SETUP_IP_LIMIT, SETUP_WINDOW_SECS).await
}

pub async fn check_setup_test_email(
    redis: &mut RedisLink,
    ip: IpAddr,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &setup_test_email_ip_key(ip),
        SETUP_TEST_EMAIL_IP_LIMIT,
        SETUP_TEST_EMAIL_WINDOW_SECS,
    )
    .await
}

pub async fn check_setup_validate(
    redis: &mut RedisLink,
    ip: IpAddr,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &setup_validate_ip_key(ip),
        SETUP_VALIDATE_IP_LIMIT,
        SETUP_VALIDATE_WINDOW_SECS,
    )
    .await
}

pub async fn check_contact_attempt(
    redis: &mut RedisLink,
    ip: IpAddr,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &contact_ip_key(ip),
        CONTACT_IP_LIMIT,
        CONTACT_WINDOW_SECS,
    )
    .await
}

/// Rate limit for avatar uploads, its own function rather than a generic
/// helper: every limit in this module names the route it protects, so the
/// windows that guard it are visible in one place and changing one cannot
/// silently change another.
///
/// Both windows are always incremented, as `check_login_attempt` does, so the
/// counts stay accurate regardless of which one is checked first.
pub async fn check_avatar_upload(
    redis: &mut RedisLink,
    user_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_windows(
        redis,
        [
            (
                &avatar_upload_burst_key(user_id),
                AVATAR_UPLOAD_BURST_LIMIT,
                AVATAR_UPLOAD_BURST_WINDOW_SECS,
            ),
            (
                &avatar_upload_hourly_key(user_id),
                AVATAR_UPLOAD_HOURLY_LIMIT,
                AVATAR_UPLOAD_HOURLY_WINDOW_SECS,
            ),
        ],
    )
    .await
}

/// A file sent to a challenge, per account. The caller fails closed.
pub async fn check_attachment_upload(
    redis: &mut RedisLink,
    user_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &attachment_upload_key(user_id),
        ATTACHMENT_UPLOAD_LIMIT,
        ATTACHMENT_UPLOAD_WINDOW_SECS,
    )
    .await
}

/// A workspace created, solo or in a team, per account. The caller fails
/// closed.
pub async fn check_workspace_creation(
    redis: &mut RedisLink,
    user_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &workspace_creation_key(user_id),
        WORKSPACE_CREATION_LIMIT,
        WORKSPACE_CREATION_WINDOW_SECS,
    )
    .await
}

/// A challenge created, per account. The caller fails closed.
pub async fn check_challenge_creation(
    redis: &mut RedisLink,
    user_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &challenge_creation_key(user_id),
        CHALLENGE_CREATION_LIMIT,
        CONTENT_CREATION_WINDOW_SECS,
    )
    .await
}

/// A tag created, per account. The caller fails closed.
pub async fn check_tag_creation(
    redis: &mut RedisLink,
    user_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &tag_creation_key(user_id),
        TAG_CREATION_LIMIT,
        CONTENT_CREATION_WINDOW_SECS,
    )
    .await
}

/// A note written, per account. The caller fails closed.
pub async fn check_note_creation(
    redis: &mut RedisLink,
    user_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &note_creation_key(user_id),
        NOTE_CREATION_LIMIT,
        CONTENT_CREATION_WINDOW_SECS,
    )
    .await
}

/// A flag read in clear, per account. The caller fails closed.
pub async fn check_flag_reveal(
    redis: &mut RedisLink,
    user_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_windows(
        redis,
        [
            (
                &flag_reveal_burst_key(user_id),
                FLAG_REVEAL_BURST_LIMIT,
                FLAG_REVEAL_BURST_WINDOW_SECS,
            ),
            (
                &flag_reveal_hourly_key(user_id),
                FLAG_REVEAL_HOURLY_LIMIT,
                FLAG_REVEAL_HOURLY_WINDOW_SECS,
            ),
        ],
    )
    .await
}

/// A search among the challenges of a workspace, per account. The caller fails
/// closed: the same list without a search has no limit and still answers.
pub async fn check_challenge_search(
    redis: &mut RedisLink,
    user_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_windows(
        redis,
        [(
            &challenge_search_key(user_id),
            CHALLENGE_SEARCH_LIMIT,
            CHALLENGE_SEARCH_WINDOW_SECS,
        )],
    )
    .await
}

/// Any write under a workspace, per account. Alone of the limits on an
/// account's writes, the caller lets it through when Redis is out of reach: a
/// solve is recorded during an outage, the quotas and the closed limits on what
/// creates rows still stand, and each write is in the feed under its author's
/// name.
pub async fn check_workspace_write(
    redis: &mut RedisLink,
    user_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_windows(
        redis,
        [
            (
                &workspace_write_burst_key(user_id),
                WORKSPACE_WRITE_BURST_LIMIT,
                WORKSPACE_WRITE_BURST_WINDOW_SECS,
            ),
            (
                &workspace_write_hourly_key(user_id),
                WORKSPACE_WRITE_HOURLY_LIMIT,
                WORKSPACE_WRITE_HOURLY_WINDOW_SECS,
            ),
        ],
    )
    .await
}

/// Team invitation by username. Both windows are always incremented, as
/// `check_login_attempt` does. The caller fails closed: a member of any team
/// could otherwise send unmetered invitations.
pub async fn check_team_invitation_by_username(
    redis: &mut RedisLink,
    author_id: Uuid,
    team_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_invitation_windows(
        redis,
        &invite_author_key("team", "username", author_id),
        &invite_scope_key("team", "username", team_id),
        INVITE_BY_USERNAME_AUTHOR_LIMIT,
        INVITE_BY_USERNAME_SCOPE_LIMIT,
    )
    .await
}

/// Team invitation by email address; see `check_team_invitation_by_username`.
pub async fn check_team_invitation_by_email(
    redis: &mut RedisLink,
    author_id: Uuid,
    team_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_invitation_windows(
        redis,
        &invite_author_key("team", "email", author_id),
        &invite_scope_key("team", "email", team_id),
        INVITE_BY_EMAIL_AUTHOR_LIMIT,
        INVITE_BY_EMAIL_SCOPE_LIMIT,
    )
    .await
}

/// Workspace invitation by username; see `check_team_invitation_by_username`.
pub async fn check_workspace_invitation_by_username(
    redis: &mut RedisLink,
    author_id: Uuid,
    workspace_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_invitation_windows(
        redis,
        &invite_author_key("workspace", "username", author_id),
        &invite_scope_key("workspace", "username", workspace_id),
        INVITE_BY_USERNAME_AUTHOR_LIMIT,
        INVITE_BY_USERNAME_SCOPE_LIMIT,
    )
    .await
}

/// Workspace invitation by email address; see
/// `check_team_invitation_by_username`.
pub async fn check_workspace_invitation_by_email(
    redis: &mut RedisLink,
    author_id: Uuid,
    workspace_id: Uuid,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_invitation_windows(
        redis,
        &invite_author_key("workspace", "email", author_id),
        &invite_scope_key("workspace", "email", workspace_id),
        INVITE_BY_EMAIL_AUTHOR_LIMIT,
        INVITE_BY_EMAIL_SCOPE_LIMIT,
    )
    .await
}

/// Whether one more unsolicited mail may go to `email` today: an invitation,
/// from any team or workspace, all counted together. Unlike the others this
/// never refuses a request: the caller answers the same way either way and
/// only skips the mail, so the answer never says whether the address was
/// flooded. A Redis failure is the caller's to treat as a refusal, which
/// here means no mail.
pub async fn check_unsolicited_mail_to_address(
    redis: &mut RedisLink,
    email: &str,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &unsolicited_mail_address_key(email),
        UNSOLICITED_MAIL_ADDRESS_LIMIT,
        UNSOLICITED_MAIL_ADDRESS_WINDOW_SECS,
    )
    .await
}

/// Whether one more sign-up mail may go to `email` today (see
/// `auth_service::register`). Its own count, by mailbox as in
/// `check_unsolicited_mail_to_address`, and never a refusal either. A Redis
/// failure means no mail.
pub async fn check_signup_mail_to_address(
    redis: &mut RedisLink,
    email: &str,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &signup_mail_address_key(email),
        SIGNUP_MAIL_ADDRESS_LIMIT,
        SIGNUP_MAIL_ADDRESS_WINDOW_SECS,
    )
    .await
}

/// Whether one more confirmation of a contact message may go to `email`
/// today. Its own count, by mailbox as in `check_unsolicited_mail_to_address`,
/// and never a refusal either: past it only the confirmation is not sent. A
/// Redis failure means no mail.
pub async fn check_contact_confirmation_to_address(
    redis: &mut RedisLink,
    email: &str,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_window(
        redis,
        &contact_confirmation_address_key(email),
        CONTACT_CONFIRMATION_ADDRESS_LIMIT,
        CONTACT_CONFIRMATION_ADDRESS_WINDOW_SECS,
    )
    .await
}

async fn check_invitation_windows(
    redis: &mut RedisLink,
    author_key: &str,
    scope_key: &str,
    author_limit: isize,
    scope_limit: isize,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_windows(
        redis,
        [
            (author_key, author_limit, INVITE_WINDOW_SECS),
            (scope_key, scope_limit, INVITE_WINDOW_SECS),
        ],
    )
    .await
}

/// How a client's address appears in every per-IP key, and the only way one
/// gets there: an IPv4 address whole, an IPv6 one by its /64.
///
/// A /64 is the smallest network an IPv6 customer gets, so it is one client:
/// counted by address, each has 2^64 budgets. Not by a larger network, which
/// some providers share between customers. An IPv4 address in its IPv6 form,
/// `::ffff:192.0.2.1`, is that IPv4 address: all of them are in one /64.
///
/// Only for the keys. What is recorded (sessions, audit) keeps the address
/// whole.
fn ip_key(ip: IpAddr) -> String {
    match ip.to_canonical() {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => {
            let [a, b, c, d, ..] = address.segments();
            format!("{}/64", Ipv6Addr::new(a, b, c, d, 0, 0, 0, 0))
        }
    }
}

fn register_ip_key(ip: IpAddr) -> String {
    format!("ratelimit:register:ip:{}", ip_key(ip))
}

/// Hashed rather than stored raw: the identifier is often an email address, and
/// Redis key names should not become another place PII sits at rest.
fn login_identifier_key(identifier: &str) -> String {
    format!(
        "ratelimit:login:identifier:{}",
        hash_opaque_token(&identifier.trim().to_lowercase())
    )
}

fn login_network_key(identifier: &str, ip: IpAddr) -> String {
    format!(
        "ratelimit:login:network:{}:{}",
        hash_opaque_token(&identifier.trim().to_lowercase()),
        ip_key(ip)
    )
}

fn login_device_key(device: Uuid) -> String {
    format!("ratelimit:login:device:{device}")
}

fn login_ip_key(ip: IpAddr) -> String {
    format!("ratelimit:login:ip:{}", ip_key(ip))
}

fn refresh_ip_key(ip: IpAddr) -> String {
    format!("ratelimit:refresh:ip:{}", ip_key(ip))
}

// Readable, as the avatar keys are: the id is an opaque uuid.
fn refresh_user_key(user_id: Uuid) -> String {
    format!("ratelimit:refresh:user:{user_id}")
}

fn forgot_email_key(email: &str) -> String {
    format!(
        "ratelimit:forgot:email:{}",
        hash_opaque_token(&email.trim().to_lowercase())
    )
}

fn forgot_ip_key(ip: IpAddr) -> String {
    format!("ratelimit:forgot:ip:{}", ip_key(ip))
}

fn reset_ip_key(ip: IpAddr) -> String {
    format!("ratelimit:reset:ip:{}", ip_key(ip))
}

fn email_resend_ip_key(ip: IpAddr) -> String {
    format!("ratelimit:resend:ip:{}", ip_key(ip))
}

fn email_verify_ip_key(ip: IpAddr) -> String {
    format!("ratelimit:verify:ip:{}", ip_key(ip))
}

fn password_change_key(user_id: Uuid) -> String {
    format!("ratelimit:password_change:user:{user_id}")
}

fn email_resend_key(user_id: Uuid) -> String {
    format!("ratelimit:resend:user:{user_id}")
}

fn email_resend_burst_key(user_id: Uuid) -> String {
    format!("ratelimit:resend:burst:user:{user_id}")
}

fn setup_ip_key(ip: IpAddr) -> String {
    format!("ratelimit:setup:ip:{}", ip_key(ip))
}

fn setup_test_email_ip_key(ip: IpAddr) -> String {
    format!("ratelimit:setup:test_email:ip:{}", ip_key(ip))
}

fn setup_validate_ip_key(ip: IpAddr) -> String {
    format!("ratelimit:setup:validate:ip:{}", ip_key(ip))
}

fn contact_ip_key(ip: IpAddr) -> String {
    format!("ratelimit:contact:ip:{}", ip_key(ip))
}

// Not hashed, unlike the login and password-reset keys: a user id is already
// an opaque uuid rather than PII, and keeping it readable makes a stuck limit
// something an operator can actually investigate.
fn avatar_upload_burst_key(user_id: Uuid) -> String {
    format!("ratelimit:avatar:burst:user:{user_id}")
}

fn avatar_upload_hourly_key(user_id: Uuid) -> String {
    format!("ratelimit:avatar:hourly:user:{user_id}")
}

fn workspace_creation_key(user_id: Uuid) -> String {
    format!("ratelimit:workspace:create:user:{user_id}")
}

fn challenge_creation_key(user_id: Uuid) -> String {
    format!("ratelimit:challenge:create:user:{user_id}")
}

fn tag_creation_key(user_id: Uuid) -> String {
    format!("ratelimit:tag:create:user:{user_id}")
}

fn flag_reveal_burst_key(user_id: Uuid) -> String {
    format!("ratelimit:flag:reveal:burst:user:{user_id}")
}

fn flag_reveal_hourly_key(user_id: Uuid) -> String {
    format!("ratelimit:flag:reveal:hourly:user:{user_id}")
}

fn challenge_search_key(user_id: Uuid) -> String {
    format!("ratelimit:challenge:search:user:{user_id}")
}

fn note_creation_key(user_id: Uuid) -> String {
    format!("ratelimit:note:create:user:{user_id}")
}

fn workspace_write_burst_key(user_id: Uuid) -> String {
    format!("ratelimit:workspace:write:burst:user:{user_id}")
}

fn workspace_write_hourly_key(user_id: Uuid) -> String {
    format!("ratelimit:workspace:write:hourly:user:{user_id}")
}

fn attachment_upload_key(user_id: Uuid) -> String {
    format!("ratelimit:attachment:hourly:user:{user_id}")
}

// Readable, as the avatar keys are: both ids are opaque uuids.
fn invite_author_key(scope: &str, path: &str, author_id: Uuid) -> String {
    format!("ratelimit:invite:{scope}:{path}:author:{author_id}")
}

fn invite_scope_key(scope: &str, path: &str, scope_id: Uuid) -> String {
    format!("ratelimit:invite:{scope}:{path}:{scope}:{scope_id}")
}

/// Hashed, as the login and password-reset keys are: the address is PII. By
/// mailbox, so that writing the address another way does not buy a fresh
/// budget.
fn unsolicited_mail_address_key(email: &str) -> String {
    format!(
        "ratelimit:mail:address:{}",
        hash_opaque_token(&mailbox(email))
    )
}

/// By mailbox and hashed, as above, under a name of its own.
fn signup_mail_address_key(email: &str) -> String {
    format!(
        "ratelimit:mail:signup:{}",
        hash_opaque_token(&mailbox(email))
    )
}

/// By mailbox and hashed, as above, under a name of its own.
fn contact_confirmation_address_key(email: &str) -> String {
    format!(
        "ratelimit:contact:confirmation:address:{}",
        hash_opaque_token(&mailbox(email))
    )
}

/// One name for the mailbox behind an address, whichever way it is written.
/// For counting only: mail goes to the address as it was given, and accounts
/// are found by it.
///
/// - Case: ignored, as the citext columns do.
/// - Domain: in its ASCII form. `ｇmail.com`, with a full-width letter, is
///   accepted as an address and is `gmail.com`.
/// - `+tag`: dropped, for every domain. Where `+` is an ordinary character,
///   `a+b@` and `a+c@` are two people who share one budget; a list of the
///   providers that do it would leave everyone else's own domain out.
/// - Dots: dropped for Gmail, which ignores them, under either of its names.
///   They count everywhere else, Google Workspace included.
///
/// There is always a name: a domain with no ASCII form leaves the lowercased
/// address, so that no odd address is ever without a cap.
fn mailbox(email: &str) -> String {
    let email = email.trim().to_lowercase();
    canonical_mailbox(&email).unwrap_or(email)
}

fn canonical_mailbox(email: &str) -> Option<String> {
    let (local, domain) = email.rsplit_once('@')?;
    // The conversion a mail client does (IDNA), as the URL parser has it.
    let url = reqwest::Url::parse(&format!("http://{domain}/")).ok()?;
    let domain = url.host_str()?.trim_end_matches('.');

    let base = match local.split_once('+') {
        Some((base, _tag)) if !base.is_empty() => base,
        _ => local,
    };
    Some(match domain {
        "gmail.com" | "googlemail.com" => format!("{}@gmail.com", base.replace('.', "")),
        _ => format!("{base}@{domain}"),
    })
}

/// Counts a request on one window, and says whether it is over `limit`.
async fn check_window(
    redis: &mut RedisLink,
    key: &str,
    limit: isize,
    window_secs: i64,
) -> Result<RateLimitDecision, redis::RedisError> {
    check_windows(redis, [(key, limit, window_secs)]).await
}

/// Counts a request on every window, each a key, its limit and its length, and
/// refuses it when one is over, with the longest delay.
///
/// In one transaction, and so in one answer. No count is left without an
/// expiry, which would refuse for good once full; and a refusal is never lost
/// to a Redis that goes between the count and the delay, or between two
/// windows, where a limit that fails open would then let the request through.
async fn check_windows<const N: usize>(
    redis: &mut RedisLink,
    windows: [(&str, isize, i64); N],
) -> Result<RateLimitDecision, redis::RedisError> {
    let mut counting = redis::pipe();
    counting.atomic();
    for (key, _, window_secs) in windows {
        let opening = SetOptions::default()
            .conditional_set(ExistenceCheck::NX)
            .with_expiration(SetExpiry::EX(window_secs.unsigned_abs()));
        counting
            .set_options(key, 0, opening)
            .ignore()
            .incr(key, 1)
            .ttl(key);
    }
    let counted: Vec<(isize, i64)> = counting.query_async(redis).await?;
    if counted.len() != N {
        return Err((
            redis::ErrorKind::UnexpectedReturnType,
            "a count is missing from the answer",
        )
            .into());
    }

    let longest = windows
        .iter()
        .zip(counted)
        .filter(|((_, limit, _), (count, _))| count > limit)
        .map(|((_, _, window_secs), (_, ttl))| delay(ttl, *window_secs))
        .max();
    Ok(
        longest.map_or(RateLimitDecision::Allowed, |retry_after_secs| {
            RateLimitDecision::Limited { retry_after_secs }
        }),
    )
}

/// How long a refused client waits: what is left of the window or, when Redis
/// does not say, the whole of it.
fn delay(ttl: i64, window_secs: i64) -> u64 {
    u64::try_from(ttl).unwrap_or(window_secs.unsigned_abs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use redis::AsyncCommands;
    use test_env::redis_door::RedisDoor;

    #[test]
    fn one_mailbox_has_one_name_however_it_is_written() {
        for (name, spellings) in [
            (
                "ada@example.test",
                &[
                    "ada@example.test",
                    " Ada@Example.Test ",
                    "ada+ctf@example.test",
                    "ada+a+b@example.test",
                    "ada+@example.test",
                    "ada@example.test.",
                    // Full-width `e`, then a full-width dot.
                    "ada@\u{ff45}xample.test",
                    "ada@example\u{ff0e}test",
                ][..],
            ),
            (
                "adalovelace@gmail.com",
                &[
                    "adalovelace@gmail.com",
                    "ada.lovelace@gmail.com",
                    "a.d.a.lovelace+ctf@gmail.com",
                    "Ada.Lovelace@GoogleMail.com",
                    "ada.lovelace@\u{ff47}mail.com",
                ],
            ),
            (
                "ada@xn--bcher-kva.example",
                &["ada@b\u{fc}cher.example", "ada@xn--bcher-kva.example"],
            ),
        ] {
            for spelling in spellings {
                assert_eq!(mailbox(spelling), name, "{spelling}");
            }
        }
    }

    #[test]
    fn two_mailboxes_keep_two_names() {
        for (one, other) in [
            // Dots are Gmail's rule alone.
            ("ada.lovelace@example.test", "adalovelace@example.test"),
            ("ada@example.test", "ada@mail.example.test"),
            ("ada@example.test", "eve@example.test"),
            // Nothing before the plus: it is the name.
            ("+ada@example.test", "+eve@example.test"),
        ] {
            assert_ne!(mailbox(one), mailbox(other), "{one} {other}");
        }
    }

    /// No ASCII form for the domain: the address itself, in lower case, never
    /// an error and never one name for all of them.
    #[test]
    fn an_address_that_cannot_be_converted_is_its_own_name() {
        for (address, name) in [
            ("Ada+Ctf@exa mple.test", "ada+ctf@exa mple.test"),
            ("Ada@xn--a.test", "ada@xn--a.test"),
            ("Ada@", "ada@"),
            ("Ada", "ada"),
        ] {
            assert_eq!(mailbox(address), name, "{address}");
        }
    }

    /// A count expires with its window, which starts with the first request
    /// and which the next ones do not move.
    #[tokio::test]
    async fn a_window_ends_when_it_was_to() {
        let client = redis::Client::open(test_env::redis_url()).expect("a Redis URL");
        let mut redis = RedisLink::new(client).await.expect("a Redis");
        let key = format!("test:window:{}", Uuid::now_v7());
        let allowed = check_window(&mut redis, &key, 2, 60).await;
        assert!(matches!(allowed, Ok(RateLimitDecision::Allowed)));
        let ttl: i64 = redis.ttl(&key).await.expect("a ttl");
        assert!((1..=60).contains(&ttl), "{ttl}");

        let _: () = redis.expire(&key, 30).await.expect("written");
        let allowed = check_window(&mut redis, &key, 2, 60).await;
        assert!(matches!(allowed, Ok(RateLimitDecision::Allowed)));
        let refused = check_window(&mut redis, &key, 2, 60).await;
        let Ok(RateLimitDecision::Limited { retry_after_secs }) = refused else {
            panic!("the third of two is refused");
        };
        assert!((1..=30).contains(&retry_after_secs), "{retry_after_secs}");
    }

    /// Over its limit, a window refuses although Redis goes right after its
    /// answer, and so do two of which the second alone is over.
    #[tokio::test]
    async fn a_refusal_is_not_lost_when_redis_goes() {
        let ample = format!("test:window:{}", Uuid::now_v7());
        let full = format!("test:window:{}", Uuid::now_v7());
        let client = redis::Client::open(test_env::redis_url()).expect("a Redis URL");
        let mut redis = RedisLink::new(client).await.expect("a Redis");
        let _: () = redis.set_ex(&full, 5, 40).await.expect("written");

        for windows in [1, 2] {
            let door = RedisDoor::new().await;
            let client = redis::Client::open(door.url.as_str()).expect("a Redis URL");
            let mut link = RedisLink::new(client).await.expect("through the door");
            door.close_after(1);
            let decision = if windows == 1 {
                check_window(&mut link, &full, 5, 60).await
            } else {
                check_windows(&mut link, [(&ample, 5, 60), (&full, 5, 60)]).await
            };
            let Ok(RateLimitDecision::Limited { retry_after_secs }) = decision else {
                panic!("{windows} window(s): the refusal is lost");
            };
            assert!((1..=40).contains(&retry_after_secs), "{retry_after_secs}");
            // The door did close: a second question would have had no answer.
            assert!(check_window(&mut link, &ample, 5, 60).await.is_err());
        }
    }

    /// A key without an end has no delay to give: the whole window, not zero.
    #[tokio::test]
    async fn a_refusal_without_a_delay_gives_the_whole_window() {
        let key = format!("test:window:{}", Uuid::now_v7());
        let client = redis::Client::open(test_env::redis_url()).expect("a Redis URL");
        let mut redis = RedisLink::new(client).await.expect("a Redis");
        let _: () = redis.set(&key, 5).await.expect("written");
        let decision = check_window(&mut redis, &key, 5, 60).await;
        let _: () = redis.del(&key).await.expect("deleted");
        assert!(matches!(
            decision,
            Ok(RateLimitDecision::Limited {
                retry_after_secs: 60
            })
        ));
    }

    /// Of two windows that are over, the client waits for the longer.
    #[tokio::test]
    async fn two_refusals_give_the_longer_delay() {
        let [short, long] = [20, 50].map(|ttl| (format!("test:window:{}", Uuid::now_v7()), ttl));
        let client = redis::Client::open(test_env::redis_url()).expect("a Redis URL");
        let mut redis = RedisLink::new(client).await.expect("a Redis");
        for (key, ttl) in [&short, &long] {
            let _: () = redis.set_ex(key, 5, *ttl).await.expect("written");
        }
        for windows in [[&short, &long], [&long, &short]] {
            let windows = windows.map(|(key, _)| (key.as_str(), 5, 60));
            let decision = check_windows(&mut redis, windows).await;
            let Ok(RateLimitDecision::Limited { retry_after_secs }) = decision else {
                panic!("both are over");
            };
            assert!((21..=50).contains(&retry_after_secs), "{retry_after_secs}");
        }
    }
}
