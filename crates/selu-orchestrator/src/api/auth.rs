use axum::{
    Json,
    extract::{FromRef, FromRequestParts, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::{
    devices::registry,
    services::auth::{self, SESSION_COOKIE, SESSION_IDLE_DAYS, SessionUser, SetupOutcome},
    state::AppState,
    web::ExternalOrigin,
};

impl FromRef<AppState> for SqlitePool {
    fn from_ref(state: &AppState) -> Self {
        state.db.clone()
    }
}

/// The signed-in caller of an `/api/v1` handler: a web session (cookie) or a
/// connected device (bearer token).
#[derive(Debug, Clone)]
pub struct ApiPrincipal(pub SessionUser);

impl std::ops::Deref for ApiPrincipal {
    type Target = SessionUser;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// A caller that proved itself with a device bearer token
/// (`Authorization: Bearer <device_token>`).
#[derive(Debug, Clone)]
pub struct ApiDevice {
    pub user: SessionUser,
    pub device_id: String,
}

/// How a request proved who it is.
#[derive(Debug, Clone)]
pub(crate) enum Caller {
    Session(SessionUser),
    Device(ApiDevice),
}

impl Caller {
    pub(crate) fn into_user(self) -> SessionUser {
        match self {
            Caller::Session(user) => user,
            Caller::Device(device) => device.user,
        }
    }
}

/// The token of an `Authorization: Bearer …` header, if the request has one.
fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

async fn resolve_device(db: &SqlitePool, token: &str) -> Result<ApiDevice, Response> {
    match registry::authenticate(db, token).await {
        Ok(Some(identity)) => Ok(ApiDevice {
            user: identity.user,
            device_id: identity.device_id,
        }),
        Ok(None) => Err(device_not_accepted(db).await),
        Err(error) => {
            // The token itself is never part of the error or the log line.
            tracing::error!("Failed to resolve a device token: {error:#}");
            Err(internal_error())
        }
    }
}

/// Identify the caller. A bearer token, when present, is the only credential
/// considered: a wrong or revoked one is refused even if a cookie came along.
pub(crate) async fn authenticate(headers: &HeaderMap, db: &SqlitePool) -> Result<Caller, Response> {
    if let Some(token) = bearer_token(headers) {
        return resolve_device(db, token).await.map(Caller::Device);
    }
    let jar = CookieJar::from_headers(headers);
    let Some(session_id) = jar.get(SESSION_COOKIE).map(Cookie::value) else {
        return Err(unauthorized());
    };
    match auth::resolve_session(db, session_id).await {
        Ok(Some(user)) => Ok(Caller::Session(user)),
        Ok(None) => Err(unauthorized()),
        Err(error) => {
            tracing::error!("Failed to resolve API session: {error:#}");
            Err(internal_error())
        }
    }
}

impl<S> FromRequestParts<S> for ApiPrincipal
where
    S: Send + Sync,
    SqlitePool: FromRef<S>,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let db = SqlitePool::from_ref(state);
        authenticate(&parts.headers, &db)
            .await
            .map(|caller| Self(caller.into_user()))
    }
}

impl<S> FromRequestParts<S> for ApiDevice
where
    S: Send + Sync,
    SqlitePool: FromRef<S>,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Some(token) = bearer_token(&parts.headers) else {
            return Err(unauthorized());
        };
        let db = SqlitePool::from_ref(state);
        resolve_device(&db, token).await
    }
}

/// An administrator signed in on the web. Device tokens never carry
/// administrator rights, even when the device belongs to an administrator:
/// they do not expire, so managing people, providers and updates stays behind
/// a password sign-in.
#[derive(Debug, Clone)]
pub struct ApiAdmin(pub ApiPrincipal);

impl std::ops::Deref for ApiAdmin {
    type Target = SessionUser;

    fn deref(&self) -> &Self::Target {
        &self.0.0
    }
}

impl<S> FromRequestParts<S> for ApiAdmin
where
    S: Send + Sync,
    SqlitePool: FromRef<S>,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let db = SqlitePool::from_ref(state);
        match authenticate(&parts.headers, &db).await? {
            Caller::Session(user) if user.is_admin => Ok(Self(ApiPrincipal(user))),
            Caller::Session(_) | Caller::Device(_) => Err(forbidden()),
        }
    }
}

#[derive(Debug, Serialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    code: &'static str,
    message: &'static str,
}

pub fn unauthorized() -> Response {
    json_error(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "Authentication is required.",
    )
}

/// The answer to a device token this Selu does not accept: the device was
/// removed here, or was never connected to this Selu.
///
/// A phone signs itself out on this answer and on no other, so it has to be
/// told apart from everything else that can say 401 on the way — a proxy, a
/// sign-in page in front of Selu, another Selu at the same address. `code`
/// says what happened and `instance` says who is answering: a fingerprint of
/// the instance id, which the phone can work out from the id it was given
/// when it was connected. The id itself is not handed to a caller that has
/// not proved who it is.
async fn device_not_accepted(db: &SqlitePool) -> Response {
    #[derive(Serialize)]
    struct Envelope {
        error: Body,
    }
    #[derive(Serialize)]
    struct Body {
        code: &'static str,
        message: &'static str,
        instance: String,
    }
    match crate::persistence::db::get_instance_id(db).await {
        Ok(instance_id) => (
            StatusCode::UNAUTHORIZED,
            Json(Envelope {
                error: Body {
                    code: "device.not_accepted",
                    message: "This device is not connected to this Selu.",
                    instance: instance_fingerprint(&instance_id),
                },
            }),
        )
            .into_response(),
        Err(error) => {
            // Without knowing who answers, nothing is said that a phone
            // would sign itself out on.
            tracing::error!("Could not load the instance id: {error:#}");
            internal_error()
        }
    }
}

/// What a refused device is shown instead of the instance id: the SHA-256 of
/// `selu-instance:<instance id>`, in hex. The phone computes the same.
pub fn instance_fingerprint(instance_id: &str) -> String {
    crate::services::digest::sha256_hex(format!("selu-instance:{instance_id}").as_bytes())
}

pub fn forbidden() -> Response {
    json_error(
        StatusCode::FORBIDDEN,
        "forbidden",
        "You do not have permission to do that.",
    )
}

pub fn internal_error() -> Response {
    json_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal_error",
        "The request could not be completed.",
    )
}

/// The shared plain-language error envelope for `/api/v1` handlers.
pub fn json_error(status: StatusCode, code: &'static str, message: &'static str) -> Response {
    (
        status,
        Json(ErrorEnvelope {
            error: ErrorBody { code, message },
        }),
    )
        .into_response()
}

/// The same envelope with the sentence in the caller's language.
pub fn json_error_in(
    language: &str,
    status: StatusCode,
    code: &'static str,
    english: &'static str,
    german: &'static str,
) -> Response {
    let message = if language.starts_with("de") {
        german
    } else {
        english
    };
    json_error(status, code, message)
}

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Deserialize)]
pub struct SetupRequest {
    pub username: String,
    #[serde(default)]
    pub display_name: String,
    pub password: String,
    #[serde(default = "default_language")]
    pub language: String,
}

fn default_language() -> String {
    "en".to_string()
}

#[derive(Debug, Serialize)]
pub struct AuthStateResponse {
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<SessionUser>,
}

#[derive(Debug, Serialize)]
struct AuthenticatedResponse {
    status: &'static str,
    user: SessionUser,
}

pub async fn state(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match auth::users_exist(&state.db).await {
        Ok(false) => Json(AuthStateResponse {
            status: "setup_required",
            user: None,
        })
        .into_response(),
        Ok(true) => {
            let user = match authenticate(&headers, &state.db).await {
                Ok(caller) => Some(caller.into_user()),
                Err(response) if response.status() == StatusCode::UNAUTHORIZED => None,
                Err(response) => return response,
            };
            Json(AuthStateResponse {
                status: if user.is_some() {
                    "authenticated"
                } else {
                    "anonymous"
                },
                user,
            })
            .into_response()
        }
        Err(error) => {
            tracing::error!("Failed to read auth setup state: {error:#}");
            internal_error()
        }
    }
}

pub async fn login(
    State(state): State<AppState>,
    ExternalOrigin(origin): ExternalOrigin,
    jar: CookieJar,
    Json(request): Json<LoginRequest>,
) -> Response {
    match auth::login(&state.db, &request.username, &request.password).await {
        Ok(Some(grant)) => (
            jar.add(session_cookie(
                grant.session_id,
                &state.base_path,
                origin.starts_with("https://"),
            )),
            Json(AuthenticatedResponse {
                status: "authenticated",
                user: grant.user,
            }),
        )
            .into_response(),
        Ok(None) => json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "The username or password is incorrect.",
        ),
        Err(error) => {
            tracing::error!("API login failed: {error:#}");
            internal_error()
        }
    }
}

pub async fn setup(
    State(state): State<AppState>,
    ExternalOrigin(origin): ExternalOrigin,
    jar: CookieJar,
    Json(request): Json<SetupRequest>,
) -> Response {
    if request.username.trim().is_empty() || request.password.is_empty() {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "Username and password are required.",
        );
    }

    match auth::setup_first_admin(
        &state.db,
        &request.username,
        &request.display_name,
        &request.password,
        &request.language,
    )
    .await
    {
        Ok(SetupOutcome::Created(grant)) => (
            jar.add(session_cookie(
                grant.session_id,
                &state.base_path,
                origin.starts_with("https://"),
            )),
            (
                StatusCode::CREATED,
                Json(AuthenticatedResponse {
                    status: "authenticated",
                    user: grant.user,
                }),
            ),
        )
            .into_response(),
        Ok(SetupOutcome::AlreadyConfigured) => json_error(
            StatusCode::CONFLICT,
            "setup_complete",
            "Setup has already been completed.",
        ),
        Err(error) => {
            tracing::error!("API setup failed: {error:#}");
            internal_error()
        }
    }
}

pub async fn logout(
    State(state): State<AppState>,
    ExternalOrigin(origin): ExternalOrigin,
    jar: CookieJar,
) -> Response {
    if let Some(cookie) = jar.get(SESSION_COOKIE)
        && let Err(error) = auth::delete_session(&state.db, cookie.value()).await
    {
        tracing::error!("API logout failed: {error:#}");
        return internal_error();
    }

    (
        jar.remove(expired_session_cookie(
            &state.base_path,
            origin.starts_with("https://"),
        )),
        Json(serde_json::json!({ "status": "anonymous" })),
    )
        .into_response()
}

/// Wraps every API route. When answering a request extended the caller's
/// sign-in (at most once a day, see `services::auth::resolve_session`), the
/// answer carries the session cookie again with its full lifetime: the
/// browser's copy has to live as long as the row. This also holds for the
/// events stream, whose headers go out when the stream opens.
pub async fn keep_signed_in(
    State(state): State<AppState>,
    ExternalOrigin(origin): ExternalOrigin,
    request: Request,
    next: Next,
) -> Response {
    let session_id = CookieJar::from_headers(request.headers())
        .get(SESSION_COOKIE)
        .map(|cookie| cookie.value().to_owned());
    let (mut response, extended) = auth::noting_extension(next.run(request)).await;

    // A handler that set the cookie itself (sign-out, a new sign-in) has the
    // last word, and a refused request renews nothing.
    let sets_session_cookie = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| value.starts_with(&format!("{SESSION_COOKIE}=")));
    if extended
        && !sets_session_cookie
        && response.status() != StatusCode::UNAUTHORIZED
        && let Some(session_id) = session_id
    {
        let cookie = session_cookie(session_id, &state.base_path, origin.starts_with("https://"));
        if let Ok(value) = HeaderValue::from_str(&cookie.to_string()) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    response
}

fn cookie_path(base_path: &str) -> String {
    if base_path.is_empty() {
        "/".to_string()
    } else {
        format!("{}/", base_path.trim_end_matches('/'))
    }
}

fn session_cookie(session_id: String, base_path: &str, secure: bool) -> Cookie<'static> {
    Cookie::build((SESSION_COOKIE, session_id))
        .path(cookie_path(base_path))
        .http_only(true)
        .secure(secure)
        .same_site(SameSite::Lax)
        .max_age(time::Duration::days(SESSION_IDLE_DAYS))
        .build()
}

fn expired_session_cookie(base_path: &str, secure: bool) -> Cookie<'static> {
    Cookie::build((SESSION_COOKIE, ""))
        .path(cookie_path(base_path))
        .http_only(true)
        .secure(secure)
        .same_site(SameSite::Lax)
        .max_age(time::Duration::ZERO)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, routing::get};
    use http_body_util::BodyExt;
    use sqlx::sqlite::SqlitePoolOptions;
    use tower::ServiceExt;

    async fn test_db() -> SqlitePool {
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&db).await.unwrap();
        db
    }

    async fn principal_handler(principal: ApiPrincipal) -> Json<SessionUser> {
        Json(principal.0)
    }

    async fn admin_handler(_admin: ApiAdmin) -> StatusCode {
        StatusCode::NO_CONTENT
    }

    async fn response_json(response: Response) -> serde_json::Value {
        let body = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn anonymous_api_auth_is_json_unauthorized() {
        let db = test_db().await;
        let app = Router::new()
            .route("/principal", get(principal_handler))
            .with_state(db);
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/principal")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response_json(response).await["error"]["code"],
            "unauthorized"
        );
    }

    #[tokio::test]
    async fn admin_only_rules_are_enforced_over_http() {
        let db = test_db().await;
        let SetupOutcome::Created(admin) =
            auth::setup_first_admin(&db, "admin", "Admin", "secret", "en")
                .await
                .unwrap()
        else {
            panic!("admin setup failed")
        };
        let password_hash: String =
            sqlx::query_scalar("SELECT password_hash FROM users WHERE id = ?")
                .bind(&admin.user.user_id)
                .fetch_one(&db)
                .await
                .unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, display_name, password_hash, is_admin, language) VALUES ('user-2', 'user', 'User', ?, 0, 'en')",
        )
        .bind(password_hash)
        .execute(&db)
        .await
        .unwrap();
        let user_session = auth::create_session(&db, "user-2").await.unwrap();

        let app = Router::new()
            .route("/admin", get(admin_handler))
            .with_state(db);
        let user_cookie = format!("{SESSION_COOKIE}={user_session}");
        let admin_cookie = format!("{SESSION_COOKIE}={}", admin.session_id);

        let user_admin_response = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/admin")
                    .header("cookie", &user_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(user_admin_response.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            response_json(user_admin_response).await["error"]["code"],
            "forbidden"
        );

        let admin_response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/admin")
                    .header("cookie", &admin_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(admin_response.status(), StatusCode::NO_CONTENT);
    }

    async fn device_handler(device: ApiDevice) -> Json<serde_json::Value> {
        Json(serde_json::json!({
            "device_id": device.device_id,
            "user_id": device.user.user_id,
        }))
    }

    fn get_with(uri: &str, headers: &[(&str, String)]) -> axum::http::Request<Body> {
        let mut builder = axum::http::Request::builder().uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, value);
        }
        builder.body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn a_device_token_signs_in_without_a_cookie_until_the_device_is_revoked() {
        use crate::devices::registry::{self, NewDevice, tests::test_credentials};

        let db = test_db().await;
        let SetupOutcome::Created(admin) =
            auth::setup_first_admin(&db, "admin", "Admin", "secret", "en")
                .await
                .unwrap()
        else {
            panic!("admin setup failed")
        };
        let user_id = admin.user.user_id.clone();
        let phone = registry::register(
            &db,
            &test_credentials(&db),
            &user_id,
            NewDevice {
                name: "Phone".into(),
                platform: "ios".into(),
                model: None,
                os_version: None,
                app_version: None,
            },
        )
        .await
        .unwrap();
        let app = Router::new()
            .route("/principal", get(principal_handler))
            .route("/device", get(device_handler))
            .route("/admin", get(admin_handler))
            .with_state(db.clone());
        let bearer = ("authorization", format!("Bearer {}", phone.device_token));
        let cookie = ("cookie", format!("{SESSION_COOKIE}={}", admin.session_id));

        let response = app
            .clone()
            .oneshot(get_with("/principal", &[bearer.clone()]))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response_json(response).await["user_id"], user_id);

        // The scheme is matched without regard to case.
        let response = app
            .clone()
            .oneshot(get_with(
                "/device",
                &[("authorization", format!("bearer {}", phone.device_token))],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response_json(response).await;
        assert_eq!(body["device_id"], phone.device_id);
        assert_eq!(body["user_id"], user_id);

        // A cookie is not a device, and a device is not an administrator.
        let response = app
            .clone()
            .oneshot(get_with("/device", &[cookie.clone()]))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let response = app
            .clone()
            .oneshot(get_with("/admin", &[bearer.clone()]))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let response = app
            .clone()
            .oneshot(get_with("/admin", &[cookie.clone()]))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        // A wrong token is refused, also when a good cookie comes with it.
        let wrong = ("authorization", "Bearer not-a-token".to_string());
        for headers in [vec![wrong.clone()], vec![wrong.clone(), cookie.clone()]] {
            for uri in ["/principal", "/device", "/admin"] {
                let response = app.clone().oneshot(get_with(uri, &headers)).await.unwrap();
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{uri}");
                assert_eq!(
                    response_json(response).await["error"]["code"],
                    "device.not_accepted"
                );
            }
        }

        // Revoking the device ends its token at once.
        assert!(
            registry::revoke(&db, &user_id, &phone.device_id)
                .await
                .unwrap()
        );
        for uri in ["/principal", "/device"] {
            let response = app
                .clone()
                .oneshot(get_with(uri, &[bearer.clone()]))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{uri}");
            // The one answer a phone signs itself out on: it says what
            // happened and which Selu says so, without naming its id.
            let body = response_json(response).await;
            assert_eq!(body["error"]["code"], "device.not_accepted");
            let instance_id = crate::persistence::db::get_instance_id(&db).await.unwrap();
            assert_eq!(
                body["error"]["instance"],
                instance_fingerprint(&instance_id)
            );
            assert!(!body.to_string().contains(&instance_id));
        }
        let response = app
            .clone()
            .oneshot(get_with("/principal", &[cookie]))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        // No credential at all is not a refused device: nothing a phone
        // would sign itself out on.
        let response = app.oneshot(get_with("/principal", &[])).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let body = response_json(response).await;
        assert_eq!(body["error"]["code"], "unauthorized");
        assert!(body["error"].get("instance").is_none());
    }

    #[test]
    fn the_fingerprint_is_the_one_the_phone_computes() {
        // The same value is pinned in the iOS tests (`StayingConnectedTests`).
        assert_eq!(
            instance_fingerprint("inst"),
            "5d69833f5fb7f1875c75f8f7e4b1a22e31625b6d06a5628e0e12cb803cc8074c"
        );
    }

    #[test]
    fn only_a_bearer_authorization_header_is_a_device_token() {
        let mut headers = HeaderMap::new();
        assert_eq!(bearer_token(&headers), None);
        headers.insert(header::AUTHORIZATION, "Basic dXNlcjpwYXNz".parse().unwrap());
        assert_eq!(bearer_token(&headers), None);
        headers.insert(header::AUTHORIZATION, "Bearer  abc ".parse().unwrap());
        assert_eq!(bearer_token(&headers), Some("abc"));
    }

    #[test]
    fn cookie_preserves_security_and_base_path_semantics() {
        let cookie = session_cookie("session".to_string(), "/selu", true);
        assert_eq!(cookie.path(), Some("/selu/"));
        assert_eq!(cookie.same_site(), Some(SameSite::Lax));
        assert_eq!(cookie.max_age(), Some(time::Duration::days(90)));
        assert_eq!(cookie.http_only(), Some(true));
        assert_eq!(cookie.secure(), Some(true));
    }

    /// The session cookie an answer sets, if it sets one.
    fn renewed_cookie(response: &Response) -> Option<Cookie<'static>> {
        response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|value| Cookie::parse(value.to_str().ok()?.to_owned()).ok())
            .find(|cookie| cookie.name() == SESSION_COOKIE)
    }

    #[tokio::test]
    async fn use_renews_the_cookie_once_a_day_and_not_on_every_request() {
        let app = crate::proactive::test_support::test_app().await;
        let db = app.state.db.clone();
        let session = auth::create_session(&db, &app.user_id).await.unwrap();
        let api = crate::api::router(app.state.clone()).with_state(app.state.clone());
        let cookie = ("cookie", format!("{SESSION_COOKIE}={session}"));
        let state_request = || get_with("/api/v1/auth/state", &[cookie.clone()]);

        // Just signed in: nothing to extend, no cookie sent again.
        let response = api.clone().oneshot(state_request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(renewed_cookie(&response), None);

        // The sign-in was last extended three days ago.
        sqlx::query(
            "UPDATE web_sessions SET expires_at = datetime('now', '+87 days') WHERE id = ?",
        )
        .bind(&session)
        .execute(&db)
        .await
        .unwrap();

        // The next use extends it and sends the same cookie with a full lifetime.
        let response = api.clone().oneshot(state_request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let renewed = renewed_cookie(&response).expect("the cookie is sent again");
        assert_eq!(renewed.value(), session);
        assert_eq!(renewed.max_age(), Some(time::Duration::days(90)));
        assert_eq!(renewed.http_only(), Some(true));
        assert_eq!(renewed.same_site(), Some(SameSite::Lax));
        assert_eq!(renewed.path(), Some("/"));
        let days_left: i64 = sqlx::query_scalar(
            "SELECT CAST(julianday(expires_at) - julianday('now') + 0.5 AS INTEGER)
             FROM web_sessions WHERE id = ?",
        )
        .bind(&session)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(days_left, 90);

        // Right after, nothing is written and nothing is sent again.
        let response = api.clone().oneshot(state_request()).await.unwrap();
        assert_eq!(renewed_cookie(&response), None);
    }

    #[tokio::test]
    async fn opening_the_events_stream_counts_as_use() {
        let app = crate::proactive::test_support::test_app().await;
        let db = app.state.db.clone();
        let session = auth::create_session(&db, &app.user_id).await.unwrap();
        sqlx::query("UPDATE web_sessions SET expires_at = datetime('now', '+2 days') WHERE id = ?")
            .bind(&session)
            .execute(&db)
            .await
            .unwrap();
        let api = crate::api::router(app.state.clone()).with_state(app.state.clone());

        let response = api
            .oneshot(get_with(
                "/api/v1/events?after=0",
                &[("cookie", format!("{SESSION_COOKIE}={session}"))],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let renewed = renewed_cookie(&response).expect("the stream's answer renews the cookie");
        assert_eq!(renewed.value(), session);
        assert_eq!(renewed.max_age(), Some(time::Duration::days(90)));
    }

    #[tokio::test]
    async fn signing_out_is_not_undone_by_the_renewal() {
        let app = crate::proactive::test_support::test_app().await;
        let db = app.state.db.clone();
        let session = auth::create_session(&db, &app.user_id).await.unwrap();
        sqlx::query("UPDATE web_sessions SET expires_at = datetime('now', '+2 days') WHERE id = ?")
            .bind(&session)
            .execute(&db)
            .await
            .unwrap();
        let api = crate::api::router(app.state.clone()).with_state(app.state.clone());
        let cookie = ("cookie", format!("{SESSION_COOKIE}={session}"));

        let response = api
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/logout")
                    .header(cookie.0, &cookie.1)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let cleared = renewed_cookie(&response).expect("sign-out clears the cookie");
        assert_eq!(cleared.value(), "");
        assert_eq!(cleared.max_age(), Some(time::Duration::ZERO));

        // The old cookie is worth nothing afterwards, and is not handed back.
        let response = api
            .oneshot(get_with("/api/v1/auth/state", &[cookie]))
            .await
            .unwrap();
        assert_eq!(response_json(response).await["status"], "anonymous");
    }
}
