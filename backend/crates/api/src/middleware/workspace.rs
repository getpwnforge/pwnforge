// crates/api/src/middleware/workspace.rs
use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::{FromRequestParts, Path};
use axum::http::request::Parts;
use domain::dto::team::TeamRole;
use domain::dto::workspace::Membership;
use domain::entities::workspaces;
use services::log_error::brief;
use services::rate_limit_service::{self, RateLimitDecision};
use services::workspace_service::{self, WorkspaceError};
use uuid::Uuid;

use crate::{error::AppError, middleware::auth::AuthUser, state::AppState};

/// Name of the path segment the extractor reads. Every route taking a
/// `WorkspaceMember<_>` must declare it, e.g. `/workspaces/{slug}/members`.
const SLUG_PARAM: &str = "slug";

/// Minimum role a route demands on the workspace named in its path.
///
/// Carried as a type so the requirement is visible in the handler signature,
/// same reasoning as `AuthUser`: it cannot be forgotten when a route is added.
pub trait RequiredRole: Send + Sync + 'static {
    const MIN: TeamRole;
    /// Whether the route only reads, whatever its method. Without it, every
    /// method but the safe ones counts in the account's writes.
    const READS: bool = false;
}

/// Zero-sized markers, one per minimum role a route actually demands. Used as
/// `WorkspaceMember<role::Admin>`, or `WorkspaceMember<role::Reading<_>>` for a
/// read made with a POST.
pub mod role {
    use super::RequiredRole;
    use domain::dto::team::TeamRole;

    pub struct Viewer;
    pub struct Member;
    pub struct Admin;
    pub struct Captain;

    impl RequiredRole for Viewer {
        const MIN: TeamRole = TeamRole::Viewer;
    }
    impl RequiredRole for Member {
        const MIN: TeamRole = TeamRole::Member;
    }
    impl RequiredRole for Admin {
        const MIN: TeamRole = TeamRole::Admin;
    }
    impl RequiredRole for Captain {
        const MIN: TeamRole = TeamRole::Captain;
    }

    /// A read sent as a POST: one no page may trigger with a link, or whose
    /// parameters have no place in a URL, and so in the access logs. It does
    /// not count as a write, so it needs a limit of its own. An archived
    /// workspace lets it through like any read: only the writes of the services
    /// look at that.
    pub struct Reading<R>(std::marker::PhantomData<R>);

    impl<R: RequiredRole> RequiredRole for Reading<R> {
        const MIN: TeamRole = R::MIN;
        const READS: bool = true;
    }
}

/// An authenticated caller admitted to the workspace in the path with at
/// least `R::MIN`, and within the rate of writes an account may make.
///
/// The private `_role` field means only this extractor can build one, so a
/// value of this type is proof the check ran. Handlers taking it must not also
/// take `AuthUser`: `user_id` is here, and the suspension lookup would run twice.
pub struct WorkspaceMember<R> {
    pub user_id: Uuid,
    pub workspace: workspaces::Model,
    pub membership: Membership,
    _role: PhantomData<R>,
}

impl<R: RequiredRole> FromRequestParts<AppState> for WorkspaceMember<R> {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let user = AuthUser::from_request_parts(parts, state).await?;

        let slug = extract_slug(parts, state).await?;

        let (workspace, membership) =
            workspace_service::get_workspace_for_member(&state.db, &slug, user.id).await?;

        if !membership.satisfies(R::MIN) {
            return Err(AppError::Forbidden);
        }
        // Last, so that a stranger is told nothing by it. Here and not on the
        // routes, so that a route added later is counted without a thought.
        if !R::READS && !parts.method.is_safe() {
            count_write(state, user.id).await?;
        }

        Ok(Self {
            user_id: user.id,
            workspace,
            membership,
            _role: PhantomData,
        })
    }
}

/// How long a write waits to be counted. Without a bound, it would wait for
/// each attempt to reach a Redis that is gone, 9.5 seconds in all.
const COUNTING: Duration = Duration::from_millis(500);

/// Counts one write against the account. Lets it through when the limiter
/// cannot answer in time, alone among the limits on an account: see
/// docs/security-invariants.md.
async fn count_write(state: &AppState, user_id: Uuid) -> Result<(), AppError> {
    let mut redis = state.redis.clone();
    let counted = tokio::time::timeout(
        COUNTING,
        rate_limit_service::check_workspace_write(&mut redis, user_id),
    )
    .await;
    let error = match counted {
        Ok(Ok(RateLimitDecision::Allowed)) => return Ok(()),
        Ok(Ok(RateLimitDecision::Limited { retry_after_secs })) => {
            return Err(AppError::RateLimited { retry_after_secs });
        }
        Ok(Err(error)) => brief(&error).to_string(),
        Err(late) => brief(&late).to_string(),
    };
    if let Some(uncounted) = state.uncounted_writes.one_more(Instant::now()) {
        tracing::error!(
            limiter = "workspace writes",
            uncounted,
            error,
            "rate limiter unavailable, writes go uncounted"
        );
    }
    Ok(())
}

/// The writes let through without a count, said once a minute at most: while
/// Redis is out, one line for each would fill the disk at the pace of the
/// writes nothing bounds any more.
#[derive(Debug, Default)]
pub struct UncountedWrites(Mutex<Uncounted>);

#[derive(Debug, Default)]
struct Uncounted {
    said_at: Option<Instant>,
    since: u64,
}

impl UncountedWrites {
    const EVERY: Duration = Duration::from_secs(60);

    /// Adds one. Returns how many there were since the last line, this one
    /// included, when another is due.
    fn one_more(&self, now: Instant) -> Option<u64> {
        let mut uncounted = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        uncounted.since += 1;
        let quiet = uncounted
            .said_at
            .is_some_and(|said| now.saturating_duration_since(said) < Self::EVERY);
        if quiet {
            return None;
        }
        uncounted.said_at = Some(now);
        Some(std::mem::take(&mut uncounted.since))
    }
}

/// Reads the `{slug}` segment without assuming it is the route's only
/// parameter, so the extractor keeps working on routes like
/// `/workspaces/{slug}/members/{user_id}`.
///
/// A segment that does not decode names no workspace, so it gets the answer
/// of every other refusal on these routes, body included.
async fn extract_slug(parts: &mut Parts, state: &AppState) -> Result<String, AppError> {
    let map = Path::<HashMap<String, String>>::from_request_parts(parts, state)
        .await
        .map_err(|rejection| {
            tracing::debug!(
                error = %brief(&rejection),
                "failed to extract slug from path parameters"
            );
            WorkspaceError::WorkspaceNotFound
        })?
        .0;

    let slug = map
        .get(SLUG_PARAM)
        .ok_or(WorkspaceError::WorkspaceNotFound)?
        .clone();

    Ok(slug)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{create_user, db, state_with_large_texts};
    use services::transfer_slots::LARGE_TEXTS;
    use tokio::net::{TcpListener, TcpStream};

    /// Redis gone, a write goes on at once. The connection manager alone would
    /// have it wait for all of its attempts.
    #[tokio::test]
    async fn a_write_does_not_wait_for_a_redis_that_is_gone() {
        let db = db().await;
        let mut state = state_with_large_texts(&db, &LARGE_TEXTS).await;
        let url = test_env::redis_url();
        let (before, address) = url.rsplit_once('@').expect("a password in the URL");
        // Without the number of the database.
        let address = address.split('/').next().unwrap_or(address).to_owned();
        let door = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let port = door.local_addr().expect("bound").port();
        let through = tokio::spawn(async move {
            let (mut near, _) = door.accept().await.expect("a client");
            let mut far = TcpStream::connect(address).await.expect("the test Redis");
            let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
        });
        let client = redis::Client::open(format!("{before}@127.0.0.1:{port}")).expect("a URL");
        state.redis = redis::aio::ConnectionManager::new(client)
            .await
            .expect("through the door");
        let user = create_user(&db).await;
        assert!(count_write(&state, user).await.is_ok());
        assert_eq!(
            state.uncounted_writes.0.lock().expect("whole").said_at,
            None
        );

        through.abort();
        for _ in 0..3 {
            let asked = Instant::now();
            assert!(count_write(&state, user).await.is_ok());
            let waited = asked.elapsed();
            assert!(waited < Duration::from_secs(2), "{waited:?}");
        }
        let uncounted = state.uncounted_writes.0.lock().expect("whole");
        assert!(uncounted.said_at.is_some());
        assert_eq!(uncounted.since, 2);
    }

    #[test]
    fn uncounted_writes_are_said_once_a_minute() {
        let writes = UncountedWrites::default();
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);

        assert_eq!(writes.one_more(at(0)), Some(1));
        for secs in 0..60 {
            assert_eq!(writes.one_more(at(secs)), None, "{secs} s");
        }
        // The sixty kept quiet, and this one.
        assert_eq!(writes.one_more(at(60)), Some(61));
        assert_eq!(writes.one_more(at(61)), None);
    }
}
