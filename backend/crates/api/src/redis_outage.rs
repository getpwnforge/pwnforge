// crates/api/src/redis_outage.rs
//
// What each use of Redis does when Redis is gone, and how long a request takes
// to say so. The table of docs/security-invariants.md, tried: a new use of
// Redis goes in both.
//
// Every request is sent with Redis there first: one refused for another reason
// would prove nothing.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use domain::entities::{challenges, instance_settings, user_emails, users};
use domain::flag::{Flag, FlagInput};
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};
use serde_json::{Value, json};
use services::email_service::InvitationKind;
use services::invitation_service::{self, InvitationMail, MailOutcome, Recipient};
use services::setup_service::BootToken;
use test_env::redis_door::RedisDoor;
use tokio::task::JoinSet;
use tower::ServiceExt;
use uuid::Uuid;

use crate::app::build_router;
use crate::test_support::{
    MailSink, config, cookie_for, create_challenge, create_team, create_team_workspace,
    create_user, db, flag_keys, fresh_ip, in_database_before_setup, in_scratch_database,
    state_through, suspend, unique,
};

/// What a request may take, the check of its session included.
const AT_MOST: Duration = Duration::from_secs(2);

const PASSWORD: &str = "a-long-test-password-1!";
/// `PASSWORD`, hashed for next to nothing: in a debug build, on a busy machine,
/// the real cost takes longer than what is timed here.
const PASSWORD_HASH: &str =
    "$argon2id$v=19$m=8,t=1,p=1$rPOsy3zfezdxrEfwm+G4kA$YemSRHgVkR+DJWgNqUpFO/uHFzv9FX2bykDORSXgq8s";
const SETUP_TOKEN: &str = "a-setup-token-long-enough-for-this-test";

/// A request, and its answer with and without Redis.
struct Case {
    name: &'static str,
    request: Request<Body>,
    with: StatusCode,
    without: StatusCode,
}

fn request(method: &str, uri: &str, cookie: Option<String>, body: Option<Value>) -> Request<Body> {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    let body = match body {
        Some(body) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    from(fresh_ip(), request.body(body).expect("a request"))
}

fn from(ip: IpAddr, mut request: Request<Body>) -> Request<Body> {
    let remote = ConnectInfo(SocketAddr::new(ip, 0));
    request.extensions_mut().insert(remote);
    request
}

struct Answer {
    status: StatusCode,
    cookies: Vec<String>,
    body: Vec<u8>,
    took: Duration,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("the body must be JSON")
    }
}

async fn send(app: &Router, request: Request<Body>) -> Answer {
    let asked = Instant::now();
    let response = app.clone().oneshot(request).await.expect("an answer");
    let status = response.status();
    let cookies = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| Some(value.to_str().ok()?.split(';').next()?.to_owned()))
        .collect();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("the body must be readable");
    Answer {
        status,
        cookies,
        body: body.to_vec(),
        took: asked.elapsed(),
    }
}

/// Sends `cases` with Redis there, then without it: closed, its connections
/// refused at once, then frozen, where every request is the first to find out.
async fn hold(db: &DatabaseConnection, token: Option<&str>, cases: impl AsyncFn() -> Vec<Case>) {
    let through = async |door: &RedisDoor| {
        let mut state = state_through(door, db, config()).await;
        if let Some(token) = token {
            state.setup_token = BootToken::new(token.to_owned());
        }
        build_router(state)
    };

    let door = RedisDoor::new().await;
    let app = through(&door).await;
    for case in cases().await {
        let answer = send(&app, case.request).await;
        let body = String::from_utf8_lossy(&answer.body);
        assert_eq!(
            answer.status, case.with,
            "{}, with Redis: {body}",
            case.name
        );
    }

    let mut wrong = Vec::new();
    let check = |wrong: &mut Vec<String>, name, how, answer: &Answer, expected: StatusCode| {
        if answer.status != expected || answer.took >= AT_MOST {
            let (status, took) = (answer.status, answer.took);
            wrong.push(format!(
                "{name}, {how}: {status} in {took:?}, not {expected}"
            ));
        }
        let unavailable = br#"{"error":"service_unavailable"}"#;
        if expected == StatusCode::SERVICE_UNAVAILABLE
            && name != "health"
            && answer.body != unavailable
        {
            let body = String::from_utf8_lossy(&answer.body);
            wrong.push(format!("{name}, {how}: {body}"));
        }
    };

    door.close();
    for case in cases().await {
        let answer = send(&app, case.request).await;
        check(&mut wrong, case.name, "closed", &answer, case.without);
    }
    // A few at a time: each waits a second.
    let mut left = cases().await.into_iter();
    loop {
        let mut beside = JoinSet::new();
        for case in left.by_ref().take(4) {
            let door = RedisDoor::new().await;
            let app = through(&door).await;
            door.freeze();
            beside.spawn(async move { (send(&app, case.request).await, case.name, case.without) });
        }
        if beside.is_empty() {
            break;
        }
        for (answer, name, without) in beside.join_all().await {
            check(&mut wrong, name, "frozen", &answer, without);
            if answer.took < Duration::from_millis(900) {
                wrong.push(format!("{name} never asked Redis"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// An account that signs in with `PASSWORD`, and its username.
async fn account(db: &DatabaseConnection, verified: bool) -> (Uuid, String) {
    let user = create_user(db).await;
    let user = users::ActiveModel {
        id: Set(user),
        password_hash: Set(PASSWORD_HASH.to_owned()),
        ..Default::default()
    }
    .update(db)
    .await
    .expect("the account must be written");
    user_emails::ActiveModel {
        id: Set(Uuid::now_v7()),
        user_id: Set(user.id),
        email: Set(format!("{}@example.test", user.username)),
        is_primary: Set(true),
        verified_at: Set(verified.then(|| chrono::Utc::now().into())),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("the address must insert");
    (user.id, user.username)
}

fn login(username: &str, password: &str) -> Request<Body> {
    let body =
        json!({ "username_or_email": username, "password": password, "turnstile_token": "" });
    request("POST", "/api/v1/auth/login", None, Some(body))
}

/// The limits nothing else stands behind: without a count, no request.
#[tokio::test]
async fn what_refuses_without_redis_refuses() {
    let db = db().await;
    let (captain, _) = account(&db, true).await;
    let team = create_team(&db, captain).await;
    let team_slug = domain::entities::teams::Entity::find_by_id(team)
        .one(&db)
        .await
        .expect("the database answers")
        .expect("the team")
        .slug;
    let workspace = create_team_workspace(&db, team, "Outage").await;
    let challenge = create_challenge(&db, workspace.id).await;
    let flag = Flag::parse(&FlagInput::new("CTF{x}".to_owned()))
        .expect("accepted")
        .expect("not blank");
    let sealed = flag_keys()
        .seal(&workspace, &challenge, &flag)
        .expect("the flag must seal");
    let slug = challenge.slug.clone();
    let mut solved: challenges::ActiveModel = challenge.into();
    solved.status = Set("solved".to_owned());
    solved.solved_at = Set(Some(chrono::Utc::now().into()));
    solved.flag_encrypted = Set(Some(sealed));
    solved.update(&db).await.expect("the flag must be kept");

    let under = format!("/api/v1/workspaces/{}", workspace.slug);
    hold(&db, None, async || {
        let as_captain = || Some(cookie_for(captain));
        let sent = |name, uri: &str, cookie, with, body: Value| Case {
            name,
            request: request("POST", uri, cookie, Some(body)),
            with,
            without: StatusCode::SERVICE_UNAVAILABLE,
        };
        let post = |name, uri: &str, with, body| sent(name, uri, as_captain(), with, body);
        let anonymous = |name, uri: &str, with, body| sent(name, uri, None, with, body);
        let address = || format!("{}@example.test", unique("a"));
        let invited = {
            let user = create_user(&db).await;
            let user = users::Entity::find_by_id(user).one(&db).await;
            user.expect("the database answers").expect("it").username
        };
        // Whose password changes: the captain keeps theirs.
        let (changing, _) = account(&db, true).await;
        let file = Request::post(format!("{under}/challenges/{slug}/attachments"))
            .header(header::COOKIE, cookie_for(captain))
            .header(header::CONTENT_LENGTH, 4)
            .header(crate::routes::attachments::FILENAME_HEADER, "a.txt")
            .body(Body::from("file"))
            .expect("a request");
        // Bytes no decoder takes: past the limit, and refused for themselves.
        let avatar = Request::post(format!("/api/v1/avatars/users/{captain}"))
            .header(header::COOKIE, cookie_for(captain))
            .body(Body::from("not an image"))
            .expect("a request");
        vec![
            anonymous(
                "register",
                "/api/v1/auth/register",
                StatusCode::FORBIDDEN,
                registration(),
            ),
            anonymous(
                "contact",
                "/api/v1/contact",
                StatusCode::NO_CONTENT,
                json!({ "name": "A visitor", "email": address(), "category": "general",
                        "message": "A message long enough to pass.", "turnstile_token": "" }),
            ),
            anonymous(
                "password/forgot",
                "/api/v1/auth/password/forgot",
                StatusCode::ACCEPTED,
                json!({ "email": address(), "turnstile_token": "" }),
            ),
            sent(
                "password change",
                "/api/v1/auth/password/change",
                Some(cookie_for(changing)),
                StatusCode::NO_CONTENT,
                json!({ "current_password": PASSWORD, "new_password": "another-long-password-1!" }),
            ),
            Case {
                name: "avatar",
                request: from(fresh_ip(), avatar),
                with: StatusCode::UNSUPPORTED_MEDIA_TYPE,
                without: StatusCode::SERVICE_UNAVAILABLE,
            },
            Case {
                name: "attachment",
                request: from(fresh_ip(), file),
                with: StatusCode::CREATED,
                without: StatusCode::SERVICE_UNAVAILABLE,
            },
            post(
                "team invitation by username",
                &format!("/api/v1/teams/{team_slug}/invitations"),
                StatusCode::CREATED,
                json!({ "default_role": "member", "username": invited }),
            ),
            post(
                "team invitation by address",
                &format!("/api/v1/teams/{team_slug}/invitations"),
                StatusCode::CREATED,
                json!({ "default_role": "member", "invited_email": address() }),
            ),
            post(
                "workspace invitation by username",
                &format!("{under}/invitations"),
                StatusCode::CREATED,
                json!({ "role": "member", "username": invited }),
            ),
            post(
                "workspace invitation by address",
                &format!("{under}/invitations"),
                StatusCode::CREATED,
                json!({ "role": "member", "invited_email": address() }),
            ),
            post(
                "workspace",
                "/api/v1/workspaces",
                StatusCode::CREATED,
                json!({ "name": "One", "color": "ember", "type": "platform",
                        "platform": "htb", "mode": "solo" }),
            ),
            post(
                "challenge",
                &format!("{under}/challenges"),
                StatusCode::CREATED,
                json!({ "name": unique("c"), "category": "pwn" }),
            ),
            post(
                "tag",
                &format!("{under}/tags"),
                StatusCode::CREATED,
                json!({ "name": unique("t")[..30].to_owned() }),
            ),
            post(
                "note",
                &format!("{under}/challenges/{slug}/notes"),
                StatusCode::CREATED,
                json!({ "title": "A note" }),
            ),
            post(
                "search",
                &format!("{under}/challenges/search"),
                StatusCode::OK,
                json!({ "q": "outage" }),
            ),
            // Without a search, the list asks nothing of Redis.
            Case {
                name: "list",
                request: request(
                    "POST",
                    &format!("{under}/challenges/search"),
                    as_captain(),
                    Some(json!({ "categories": ["pwn"] })),
                ),
                with: StatusCode::OK,
                without: StatusCode::OK,
            },
            Case {
                name: "flag",
                request: request(
                    "POST",
                    &format!("{under}/challenges/{slug}/flag/reveal"),
                    as_captain(),
                    None,
                ),
                with: StatusCode::OK,
                without: StatusCode::SERVICE_UNAVAILABLE,
            },
            Case {
                name: "health",
                request: request("GET", "/api/v1/health", None, None),
                with: StatusCode::OK,
                without: StatusCode::SERVICE_UNAVAILABLE,
            },
        ]
    })
    .await;
}

fn registration() -> Value {
    let name = format!("u{}", &Uuid::now_v7().simple().to_string()[1..]);
    json!({
        "email": format!("{name}@example.test"),
        "username": name,
        "password": PASSWORD,
        "legal": {
            "terms_version": domain::legal::CURRENT_TERMS_VERSION,
            "privacy_version": domain::legal::CURRENT_PRIVACY_VERSION,
        },
        "turnstile_token": "",
    })
}

/// The limits in front of something that holds without them, a password or a
/// token, and the writes under a workspace. The session is read from the
/// database, so a suspended account stays out.
#[tokio::test]
async fn what_goes_on_without_redis_goes_on() {
    let db = db().await;
    let (member, username) = account(&db, true).await;
    let (suspended, suspended_name) = account(&db, true).await;
    suspend(&db, suspended, true).await;
    let team = create_team(&db, member).await;
    let workspace = create_team_workspace(&db, team, "Outage").await;
    let app = crate::test_support::app(&db).await;

    hold(&db, None, async || {
        let same = |name, request, status| Case {
            name,
            request,
            with: status,
            without: status,
        };
        let token = |path: &str, body: Value| {
            let uri = format!("/api/v1/auth/{path}");
            request("POST", &uri, None, Some(body))
        };
        let signed_in = send(&app, login(&username, PASSWORD)).await;
        let kept = |name| {
            let named = |cookie: &&String| cookie.starts_with(name);
            let cookie = signed_in.cookies.iter().find(named);
            cookie.expect("signed in").clone()
        };
        let mut known_device = login(&username, PASSWORD);
        let cookie = kept("known_device=").parse().expect("a header");
        known_device.headers_mut().insert(header::COOKIE, cookie);
        // An account of its own each time: it gets one link a minute.
        let (_, unverified) = account(&db, false).await;
        let handle = send(&app, login(&unverified, PASSWORD)).await.json();
        let under = format!("/api/v1/workspaces/{}", workspace.slug);
        vec![
            same("login", login(&username, PASSWORD), StatusCode::OK),
            same("login, known device", known_device, StatusCode::OK),
            same(
                "login, wrong password",
                login(&username, "not-the-password-1!"),
                StatusCode::UNAUTHORIZED,
            ),
            same(
                "login, suspended",
                login(&suspended_name, PASSWORD),
                StatusCode::UNAUTHORIZED,
            ),
            same(
                "refresh",
                request(
                    "POST",
                    "/api/v1/auth/refresh",
                    Some(kept("refresh_token=")),
                    None,
                ),
                StatusCode::OK,
            ),
            // Past the limit, to the token.
            same(
                "password/reset",
                token(
                    "password/reset",
                    json!({ "token": "x", "new_password": "another-long-password-1!" }),
                ),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            same(
                "email/preview",
                token("email/preview", json!({ "token": "x" })),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            same(
                "email/verify",
                token("email/verify", json!({ "token": "x", "username": "abc" })),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            same(
                "email/resend",
                token("email/resend", json!({ "token": handle["resend_token"] })),
                StatusCode::ACCEPTED,
            ),
            same(
                "session",
                request("GET", "/api/v1/auth/me", Some(cookie_for(member)), None),
                StatusCode::OK,
            ),
            same(
                "session, suspended",
                request("GET", "/api/v1/auth/me", Some(cookie_for(suspended)), None),
                StatusCode::UNAUTHORIZED,
            ),
            same(
                "read under a workspace",
                request("GET", &under, Some(cookie_for(member)), None),
                StatusCode::OK,
            ),
            same(
                "write under a workspace",
                request(
                    "PATCH",
                    &under,
                    Some(cookie_for(member)),
                    Some(json!({ "name": "Outage" })),
                ),
                StatusCode::OK,
            ),
        ]
    })
    .await;
}

/// The setup, where anyone with the token could otherwise send mail and try
/// passwords without a count.
#[tokio::test]
async fn the_setup_refuses_without_redis() {
    in_database_before_setup(|db| async move {
        hold(&db, Some(SETUP_TOKEN), async || {
            let case = |name, uri, body: Value| {
                let mut request = request("POST", uri, None, Some(body));
                let token = SETUP_TOKEN.parse().expect("a header");
                request.headers_mut().insert("x-setup-token", token);
                Case {
                    name,
                    request,
                    // The last one, past its limit, on a timezone that does not
                    // exist: the setup stays to run.
                    with: StatusCode::UNPROCESSABLE_ENTITY,
                    without: StatusCode::SERVICE_UNAVAILABLE,
                }
            };
            let admin = json!({
                "admin_username": "operator",
                "admin_email": "operator@example.test",
                "admin_password": PASSWORD,
            });
            let mut setup = admin.clone();
            setup["default_locale"] = json!("en");
            setup["default_timezone"] = json!("Nowhere/Nothing");
            setup["allow_public_signup"] = json!(false);
            setup["hide_landing_page"] = json!(false);
            vec![
                Case {
                    with: StatusCode::NO_CONTENT,
                    ..case(
                        "setup test mail",
                        "/api/v1/setup/test-email",
                        json!({ "to": "operator@example.test" }),
                    )
                },
                Case {
                    with: StatusCode::NO_CONTENT,
                    ..case("setup validation", "/api/v1/setup/validate-admin", admin)
                },
                case("setup", "/api/v1/setup", setup),
            ]
        })
        .await;
    })
    .await;
}

/// The caps on what one address is sent. Redis goes after the request was let
/// in, so the request succeeds, and the mail nobody can count stays.
#[tokio::test]
async fn a_mail_that_cannot_be_counted_is_not_sent() {
    in_scratch_database(|db| async move {
        instance_settings::ActiveModel {
            id: Set(services::instance_service::SETTINGS_ID),
            allow_public_signup: Set(true),
            ..Default::default()
        }
        .update(&db)
        .await
        .expect("the signup must open");

        for gone in [false, true] {
            let sink = MailSink::start().await;
            let door = RedisDoor::new().await;
            let app = build_router(state_through(&door, &db, sink.config()).await);
            if gone {
                // The count of the request itself.
                door.close_after(1);
            }
            let body = registration();
            let to = body["email"].as_str().expect("an address").to_owned();
            let answer = send(
                &app,
                request("POST", "/api/v1/auth/register", None, Some(body)),
            )
            .await;
            assert_eq!(answer.status, StatusCode::ACCEPTED);
            let sent = sink.settle().await;
            let expected = if gone { vec![] } else { vec![vec![to]] };
            let sent: Vec<_> = sent.into_iter().map(|mail| mail.to).collect();
            assert_eq!(sent, expected, "sign-up, Redis gone: {gone}");
        }

        for gone in [false, true] {
            let sink = MailSink::start().await;
            let door = RedisDoor::new().await;
            let app = build_router(state_through(&door, &db, sink.config()).await);
            if gone {
                door.close_after(1);
            }
            let body = json!({
                "name": "A visitor",
                "email": format!("{}@example.test", unique("v")),
                "category": "general",
                "message": "A message long enough to pass.",
                "turnstile_token": "",
            });
            let answer = send(&app, request("POST", "/api/v1/contact", None, Some(body))).await;
            assert_eq!(answer.status, StatusCode::NO_CONTENT);
            // The operator's, always, and the visitor's.
            let expected = if gone { 1 } else { 2 };
            assert_eq!(sink.settle().await.len(), expected, "contact: {gone}");
        }

        let sink = MailSink::start().await;
        let door = RedisDoor::new().await;
        let mut state = state_through(&door, &db, sink.config()).await;
        for (gone, outcome) in [
            (false, MailOutcome::Sent),
            (true, MailOutcome::LimiterUnavailable),
        ] {
            if gone {
                door.close();
            }
            let to = Recipient {
                email: format!("{}@example.test", unique("i")),
                locale: "en".to_owned(),
            };
            let mail = InvitationMail {
                kind: InvitationKind::Team,
                name: "A team",
                token: "token",
                expires_at: chrono::Utc::now(),
            };
            let sent =
                invitation_service::send_mail(&mut state.redis, &state.config, &to, mail).await;
            assert_eq!(sent, outcome);
        }
        assert_eq!(sink.settle().await.len(), 1);
    })
    .await;
}

/// A Redis that answers after 100 or 300 ms is slow, not gone: what refuses
/// without it answers, and the count is kept.
#[tokio::test]
async fn a_slow_redis_still_counts() {
    let db = db().await;
    let slow = [100, 300].map(|millis| {
        let db = &db;
        async move {
            let door = RedisDoor::new().await;
            door.slow(Duration::from_millis(millis));
            let state = state_through(&door, db, config()).await;
            let uncounted = state.uncounted_writes.clone();
            let app = build_router(state);
            let (user, username) = account(db, true).await;
            let team = create_team(db, user).await;
            let workspace = create_team_workspace(db, team, "Slow").await;

            for _ in 0..3 {
                let answer = send(&app, login(&username, PASSWORD)).await;
                assert_eq!(answer.status, StatusCode::OK, "{millis} ms");
            }
            for _ in 0..3 {
                let uri = format!("/api/v1/workspaces/{}/tags", workspace.slug);
                let body = json!({ "name": unique("t")[..30].to_owned() });
                let tag = request("POST", &uri, Some(cookie_for(user)), Some(body));
                let answer = send(&app, tag).await;
                assert_eq!(answer.status, StatusCode::CREATED, "{millis} ms");
                assert!(answer.took >= Duration::from_millis(millis));
            }
            assert!(uncounted.none(), "{millis} ms");
        }
    });
    let [a, b] = slow;
    tokio::join!(a, b);
}

/// The same process, Redis stopped then started again.
#[tokio::test]
async fn everything_is_back_with_redis() {
    let db = db().await;
    let door = RedisDoor::new().await;
    let app = build_router(state_through(&door, &db, config()).await);
    let health = || request("GET", "/api/v1/health", None, None);
    for leave in [RedisDoor::close, RedisDoor::freeze] {
        leave(&door);
        let refused = send(&app, health()).await;
        assert_eq!(refused.status, StatusCode::SERVICE_UNAVAILABLE);
        door.open();
        let back = async {
            while send(&app, health()).await.status != StatusCode::OK {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(8), back)
            .await
            .expect("Redis must be found again");
    }
}
