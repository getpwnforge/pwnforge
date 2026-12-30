// backend/crates/api/src/middleware/transfer.rs

//! What the route that receives files needs around it, being outside the
//! layers `app.rs` puts around all the others.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{FromRequestParts, Request, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use services::background::BackgroundTasks;
use services::transfer;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::error::AppError;

/// How long what is left of a refused body is read for.
const READ_OUT: Duration = Duration::from_secs(10);

/// Answers a refusal at once, then reads what is left of the body and throws it
/// away. Without that, the connection closes on a client that is still sending,
/// and the answer is lost: behind nginx, a refusal turns into a 502.
pub async fn finish_reading(
    State(background): State<BackgroundTasks>,
    request: Request,
    next: Next,
) -> Response {
    let (parts, body) = request.into_parts();
    let (lent, loan) = transfer::lend(body);
    let response = next.run(Request::from_parts(parts, Body::new(lent))).await;
    if let Some(rest) = loan.unread() {
        background.spawn(transfer::read_out(rest, READ_OUT));
    }
    response
}

/// What `count_opening` shares with the common layers.
#[derive(Clone)]
pub struct OpeningBounds {
    pub in_flight: Arc<Semaphore>,
    pub timeout: Duration,
}

/// One of the places all requests share, held until a file starts to come, or
/// until the request is refused. Whoever drops it says that the opening is
/// over.
pub struct Opening(#[expect(dead_code, reason = "held, never read")] Arc<Held>);

struct Held {
    _place: OwnedSemaphorePermit,
    _over: oneshot::Sender<Infallible>,
}

/// Counts and times what comes before the first byte of a file as the common
/// layers do a whole request, the wait for a place included, with the same bare
/// 408 when it is too long. What comes after has its own bounds:
/// `transfer_slots` and `transfer::Pace`.
///
/// The handler has to take the `Opening`, and drop it when the file starts.
pub async fn count_opening(
    State(bounds): State<OpeningBounds>,
    mut request: Request,
    next: Next,
) -> Response {
    let deadline = Instant::now() + bounds.timeout;
    let Ok(Ok(place)) = timeout_at(deadline, bounds.in_flight.acquire_owned()).await else {
        return StatusCode::REQUEST_TIMEOUT.into_response();
    };
    let (over, opened) = oneshot::channel();
    request.extensions_mut().insert(Shared(Arc::new(Held {
        _place: place,
        _over: over,
    })));

    let mut response = std::pin::pin!(next.run(request));
    tokio::select! {
        response = &mut response => return response,
        _ = opened => {}
        () = sleep_until(deadline) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    }
    response.await
}

/// On its way from the layer to the handler. `Clone` because extensions ask
/// for it: it is taken out, never cloned.
#[derive(Clone)]
struct Shared(Arc<Held>);

impl<S: Send + Sync> FromRequestParts<S> for Opening {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, AppError> {
        match parts.extensions.remove::<Shared>() {
            Some(Shared(held)) => Ok(Self(held)),
            None => {
                tracing::error!("a route takes an Opening outside of count_opening");
                Err(AppError::ServiceUnavailable)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::routing::post;
    use tokio::sync::Notify;
    use tower::ServiceExt;

    /// A route that waits on `opening`, then drops its `Opening`, then waits on
    /// `file` before it answers 200.
    struct Route {
        app: Router,
        in_flight: Arc<Semaphore>,
        opening: Arc<Notify>,
        file: Arc<Notify>,
    }

    fn route(places: usize, timeout: Duration) -> Route {
        let in_flight = Arc::new(Semaphore::new(places));
        let (opening, file) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let (until_open, until_done) = (Arc::clone(&opening), Arc::clone(&file));
        let handler = move |held: Opening| async move {
            until_open.notified().await;
            drop(held);
            until_done.notified().await;
        };
        let bounds = OpeningBounds {
            in_flight: Arc::clone(&in_flight),
            timeout,
        };
        let app = Router::new()
            .route("/", post(handler))
            .layer(axum::middleware::from_fn_with_state(bounds, count_opening));
        Route {
            app,
            in_flight,
            opening,
            file,
        }
    }

    impl Route {
        fn send(&self) -> tokio::task::JoinHandle<StatusCode> {
            let request = Request::post("/").body(Body::empty()).expect("a request");
            let sent = self.app.clone().oneshot(request);
            tokio::spawn(async move { sent.await.expect("an answer").status() })
        }

        async fn free(&self, places: usize) {
            let until = async {
                while self.in_flight.available_permits() != places {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            };
            tokio::time::timeout(Duration::from_secs(5), until)
                .await
                .unwrap_or_else(|_| panic!("{places} places must be free"));
        }
    }

    /// The place is held until the file starts, and the clock runs until then:
    /// the file itself takes the time it takes.
    #[tokio::test]
    async fn only_the_opening_is_counted_and_timed() {
        let route = route(1, Duration::from_millis(200));
        let first = route.send();
        route.free(0).await;
        route.opening.notify_one();
        route.free(1).await;

        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!first.is_finished(), "past the deadline of an opening");
        route.file.notify_one();
        assert_eq!(first.await.expect("no panic"), StatusCode::OK);
    }

    /// One that lasts is a 408, whether it waited for its place or had it, and
    /// leaves no place taken.
    #[tokio::test]
    async fn an_opening_that_lasts_is_cut() {
        let route = route(1, Duration::from_millis(200));
        let (first, second) = (route.send(), route.send());
        assert_eq!(first.await.expect("no panic"), StatusCode::REQUEST_TIMEOUT);
        assert_eq!(second.await.expect("no panic"), StatusCode::REQUEST_TIMEOUT);
        route.free(1).await;
    }

    /// A handler that would take one without the layer is refused, not run
    /// uncounted.
    #[tokio::test]
    async fn no_opening_without_its_layer() {
        let app: Router = Router::new().route("/", post(|_: Opening| async {}));
        let request = Request::post("/").body(Body::empty()).expect("a request");
        let status = app.oneshot(request).await.expect("an answer").status();
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }
}
