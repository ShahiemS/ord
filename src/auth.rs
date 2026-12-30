mod assets;
mod content;
mod customizer;
mod icons;
mod media;
mod menus;
mod not_found;
mod permalinks;
mod plugins;
mod themes;
mod updates;
mod web;
mod workspaces;

use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{MySqlPool, Row};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

const SESSION_SECONDS: u64 = 86400;
const USER_COLUMNS: &str = "id, email, username, DATE_FORMAT(registered_at, '%Y-%m-%dT%H:%i:%sZ') AS registered_at, DATE_FORMAT(last_login_at, '%Y-%m-%dT%H:%i:%sZ') AS last_login_at";

type ApiResult<T> = Result<T, ApiError>;

#[derive(Clone)]
struct AppState {
    pool: MySqlPool,
    secure_cookies: bool,
    dummy_hash: String,
    hashing: Arc<Semaphore>,
    attempts: Arc<Mutex<HashMap<IpAddr, (Instant, u32)>>>,
}

struct ApiError(StatusCode, &'static str);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(ErrorBody { error: self.1 })).into_response()
    }
}

#[derive(Serialize)]
struct ErrorBody {
    error: &'static str,
}

fn internal(_: impl std::fmt::Display) -> ApiError {
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "An internal error occurred",
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Register {
    email: String,
    username: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    #[serde(alias = "email", alias = "username")]
    identifier: String,
    password: String,
}

#[derive(Serialize)]
struct User {
    id: u64,
    email: String,
    username: String,
    registered_at: String,
    last_login_at: Option<String>,
}

fn user_from_row(row: sqlx::mysql::MySqlRow) -> ApiResult<User> {
    Ok(User {
        id: row.try_get("id").map_err(internal)?,
        email: row.try_get("email").map_err(internal)?,
        username: row.try_get("username").map_err(internal)?,
        registered_at: row.try_get("registered_at").map_err(internal)?,
        last_login_at: row.try_get("last_login_at").map_err(internal)?,
    })
}

pub async fn initialize(pool: &MySqlPool) -> Result<(), sqlx::Error> {
    sqlx::query(&crate::db::sql(
        "CREATE TABLE IF NOT EXISTS users (
        id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
        email VARCHAR(254) CHARACTER SET ascii COLLATE ascii_general_ci NOT NULL UNIQUE,
        username VARCHAR(32) CHARACTER SET ascii COLLATE ascii_general_ci NOT NULL UNIQUE,
        password_hash VARCHAR(255) CHARACTER SET ascii NOT NULL,
        registered_at DATETIME NOT NULL,
        last_login_at DATETIME NULL,
        current_workspace_id BIGINT UNSIGNED NULL
    ) ENGINE=InnoDB",
    ))
    .execute(pool)
    .await?;
    sqlx::query(&crate::db::sql(
        "CREATE TABLE IF NOT EXISTS sessions (
        token_hash BINARY(32) NOT NULL PRIMARY KEY,
        user_id BIGINT UNSIGNED NOT NULL,
        expires_at DATETIME NOT NULL,
        INDEX (expires_at),
        FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
    ) ENGINE=InnoDB",
    ))
    .execute(pool)
    .await?;
    sqlx::query(&crate::db::sql(
        "CREATE TABLE IF NOT EXISTS password_resets (
        token_hash BINARY(32) NOT NULL PRIMARY KEY,
        user_id BIGINT UNSIGNED NOT NULL,
        expires_at DATETIME NOT NULL,
        INDEX (expires_at),
        FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE
    ) ENGINE=InnoDB",
    ))
    .execute(pool)
    .await?;
    workspaces::initialize(pool).await?;
    media::initialize(pool).await?;
    content::initialize(pool).await?;
    customizer::initialize(pool).await?;
    permalinks::initialize(pool).await?;
    themes::initialize(pool).await?;
    menus::initialize(pool).await?;
    plugins::initialize(pool).await?;
    let has_column: i64 = sqlx::query_scalar(&crate::db::sql(
        "SELECT COUNT(*) FROM information_schema.COLUMNS
        WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'users' AND COLUMN_NAME = 'current_workspace_id'",
    ))
    .fetch_one(pool)
    .await?;
    if has_column == 0 {
        sqlx::query(&crate::db::sql(
            "ALTER TABLE users ADD COLUMN current_workspace_id BIGINT UNSIGNED NULL",
        ))
        .execute(pool)
        .await
        .or_else(|error| {
            if error.to_string().contains("Duplicate column name") {
                Ok(sqlx::mysql::MySqlQueryResult::default())
            } else {
                Err(error)
            }
        })?;
    }
    let has_fk: i64 = sqlx::query_scalar(&crate::db::sql(
        "SELECT COUNT(*) FROM information_schema.TABLE_CONSTRAINTS
        WHERE CONSTRAINT_SCHEMA = DATABASE() AND TABLE_NAME = 'users'
        AND CONSTRAINT_NAME = 'fk_current_workspace' AND CONSTRAINT_TYPE = 'FOREIGN KEY'",
    ))
    .fetch_one(pool)
    .await?;
    if has_fk == 0 {
        sqlx::query(&crate::db::sql("ALTER TABLE users ADD CONSTRAINT fk_current_workspace FOREIGN KEY (current_workspace_id) REFERENCES workspaces(id) ON DELETE SET NULL"))
            .execute(pool)
            .await
            .or_else(|error| {
                let message = error.to_string();
                if message.contains("Duplicate") || message.contains("already exists") {
                    Ok(sqlx::mysql::MySqlQueryResult::default())
                } else {
                    Err(error)
                }
            })?;
    }
    Ok(())
}

pub async fn router(
    pool: MySqlPool,
    secure_cookies: bool,
) -> Result<Router, Box<dyn std::error::Error>> {
    let dummy_hash = tokio::task::spawn_blocking(|| hash_password("unused-dummy-password"))
        .await?
        .map_err(|_| "Could not initialize password hashing")?;
    let state = AppState {
        pool,
        secure_cookies,
        dummy_hash,
        hashing: Arc::new(Semaphore::new(4)),
        attempts: Arc::new(Mutex::new(HashMap::new())),
    };
    plugins::forms::start_cleanup(state.pool.clone());
    let credentials = Router::new()
        .route("/ord-manage/auth/register", post(register))
        .route("/ord-manage/auth/login", post(login))
        .route("/ord-manage/login", post(web::login))
        .route("/ord-manage/register", post(web::register))
        .route("/ord-manage/forgot-password", post(web::forgot_password))
        .route("/ord-manage/reset-password", post(web::reset_password))
        .route("/ord-manage/account", post(web::update_account))
        .route(
            "/ord-manage/workspaces/new",
            post(workspaces::create).layer(DefaultBodyLimit::max(131072)),
        )
        .route(
            "/ord-manage/workspaces/{id}/edit",
            post(workspaces::update).layer(DefaultBodyLimit::max(131072)),
        )
        .route_layer(middleware::from_fn_with_state(state.clone(), rate_limit))
        .route_layer(middleware::from_fn(web::form_errors));
    Ok(Router::new()
        .merge(credentials)
        .route("/", get(site_or_admin_home))
        .route("/ord-manage/auth/me", get(me))
        .route("/ord-manage/auth/logout", post(logout))
        .merge(web::routes())
        .merge(workspaces::routes())
        .merge(content::routes())
        .merge(customizer::routes())
        .merge(media::routes())
        .merge(permalinks::routes())
        .merge(plugins::routes())
        .merge(themes::routes())
        .merge(menus::routes())
        .merge(updates::routes())
        .fallback_service(get(permalinks::public_by_domain).with_state(state.clone()))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            not_found::monitor,
        ))
        .layer(DefaultBodyLimit::max(4096))
        .layer(middleware::from_fn(response_policy))
        .layer(middleware::from_fn(web::security_headers))
        .with_state(state))
}

async fn site_or_admin_home(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Response {
    if let Some(response) = permalinks::public_home(
        &state,
        &headers,
        &uri,
        peer.map(|Extension(ConnectInfo(peer))| peer),
    )
    .await
    {
        return response;
    }
    Redirect::to("/ord-manage/").into_response()
}

async fn response_policy(request: Request, next: Next) -> Response {
    let started = Instant::now();
    // Log the route pattern only. URLs can contain upload keys and private data.
    let route = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .cloned();
    let mut response = next.run(request).await;
    let elapsed = started.elapsed();
    if elapsed >= Duration::from_secs(1) {
        eprintln!(
            "[slow request] route={} status={} duration_ms={}",
            route.as_ref().map_or("public", |path| path.as_str()),
            response.status().as_u16(),
            elapsed.as_millis()
        );
    }
    let status = response.status();
    let headers = response.headers_mut();
    // Only successful assets may opt in to caching. Keep pages, cookies,
    // redirects and failures private even under an asset-like URL.
    if headers.contains_key(header::SET_COOKIE)
        || !matches!(status, StatusCode::OK | StatusCode::NOT_MODIFIED)
        || !headers.get(header::CACHE_CONTROL).is_some_and(|policy| {
            policy.as_bytes().starts_with(b"public,") || policy == "private, no-cache"
        })
    {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(
            "server-timing",
            HeaderValue::from_str(&format!("app;dur={:.1}", elapsed.as_secs_f64() * 1000.0))
                .expect("numeric duration"),
        );
    }
    response
}

async fn rate_limit(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> ApiResult<Response> {
    let ip = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.0.ip())
        .unwrap_or(IpAddr::from([127, 0, 0, 1]));
    {
        let mut attempts = state.attempts.lock().map_err(internal)?;
        attempts.retain(|_, (start, _)| start.elapsed() < Duration::from_secs(60));
        if attempts.len() >= 10000 && !attempts.contains_key(&ip) {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "Try again later"));
        }
        let entry = attempts.entry(ip).or_insert((Instant::now(), 0));
        if entry.1 >= 20 {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "Try again later"));
        }
        entry.1 += 1;
    }
    Ok(next.run(request).await)
}

fn normalize_email(email: &str) -> ApiResult<String> {
    let email = email.trim().to_ascii_lowercase();
    let valid = email.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty()
            && local.len() <= 64
            && !local.starts_with('.')
            && !local.ends_with('.')
            && !local.contains("..")
            && local
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_`{|}~".contains(&c))
            && domain.contains('.')
            && domain.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
    });
    if email.len() > 254 || !valid {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Provide a valid email address",
        ));
    }
    Ok(email)
}

fn valid_username(username: &str) -> bool {
    (3..=32).contains(&username.len())
        && username
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn normalize_identifier(identifier: &str) -> ApiResult<String> {
    let identifier = identifier.trim();
    if identifier.contains('@') {
        normalize_email(identifier)
    } else if valid_username(identifier) {
        Ok(identifier.to_ascii_lowercase())
    } else {
        Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Provide a valid email address or username",
        ))
    }
}

fn validate_registration(input: &Register) -> ApiResult<()> {
    if !valid_username(&input.username) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Username must be 3-32 letters, numbers, or underscores",
        ));
    }
    if input.password.chars().count() < 8 || input.password.len() > 128 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Password must be at least 8 characters",
        ));
    }
    Ok(())
}

fn hash_password(password: &str) -> ApiResult<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(internal)
}

pub(crate) async fn create_account(
    pool: &MySqlPool,
    email: &str,
    username: &str,
    password: &str,
) -> Result<u64, &'static str> {
    let email = normalize_email(email).map_err(|error| error.1)?;
    if !valid_username(username) {
        return Err("Username must be 3-32 letters, numbers, or underscores");
    }
    if password.chars().count() < 8 || password.len() > 128 {
        return Err("Password must be at least 8 characters");
    }
    let password = password.to_owned();
    let hash = tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(|_| "Could not secure the password")?
        .map_err(|error| error.1)?;
    let result = sqlx::query(&crate::db::sql("INSERT INTO users (email, username, password_hash, registered_at) VALUES (?, ?, ?, UTC_TIMESTAMP())"))
        .bind(email).bind(username).bind(hash).execute(pool).await
        .map_err(|error| {
            if error.as_database_error().is_some_and(|error| error.is_unique_violation()) {
                "Email or username is already registered"
            } else {
                "Could not create the account"
            }
        })?;
    Ok(result.last_insert_id())
}

async fn register(
    State(state): State<AppState>,
    Json(input): Json<Register>,
) -> ApiResult<impl IntoResponse> {
    let email = normalize_email(&input.email)?;
    validate_registration(&input)?;
    let permit = state
        .hashing
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "Try again later"))?;
    let hash = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        hash_password(&input.password)
    })
    .await
    .map_err(internal)??;
    let result = sqlx::query(&crate::db::sql("INSERT INTO users (email, username, password_hash, registered_at) VALUES (?, ?, ?, UTC_TIMESTAMP())"))
        .bind(email).bind(input.username).bind(hash).execute(&state.pool).await
        .map_err(|error| {
            if error.as_database_error().is_some_and(|error| error.is_unique_violation()) {
                ApiError(StatusCode::CONFLICT, "Email or username is already registered")
            } else { internal(error) }
        })?;
    let user = fetch_user(&state.pool, result.last_insert_id()).await?;
    Ok((StatusCode::CREATED, Json(user)))
}

async fn fetch_user(pool: &MySqlPool, id: u64) -> ApiResult<User> {
    let row = sqlx::query(&crate::db::sql(&format!(
        "SELECT {USER_COLUMNS} FROM users WHERE id = ?"
    )))
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(internal)?;
    user_from_row(row)
}

async fn login(
    State(state): State<AppState>,
    Json(input): Json<Login>,
) -> ApiResult<impl IntoResponse> {
    let unauthorized = || {
        ApiError(
            StatusCode::UNAUTHORIZED,
            "Invalid email/username or password",
        )
    };
    let identifier = normalize_identifier(&input.identifier).map_err(|_| unauthorized())?;
    if input.password.len() > 128 {
        return Err(unauthorized());
    }
    let row = sqlx::query(&crate::db::sql(
        "SELECT id, password_hash FROM users WHERE email = ? OR username = ?",
    ))
    .bind(&identifier)
    .bind(&identifier)
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?;
    let (id, hash) = match row {
        Some(row) => (
            Some(row.try_get::<u64, _>("id").map_err(internal)?),
            row.try_get::<String, _>("password_hash")
                .map_err(internal)?,
        ),
        None => (None, state.dummy_hash.clone()),
    };
    let permit = state
        .hashing
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "Try again later"))?;
    let valid = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        PasswordHash::new(&hash).is_ok_and(|hash| {
            Argon2::default()
                .verify_password(input.password.as_bytes(), &hash)
                .is_ok()
        })
    })
    .await
    .map_err(internal)?;
    let id = id.filter(|_| valid).ok_or_else(unauthorized)?;
    let token = new_token();
    let mut tx = state.pool.begin().await.map_err(internal)?;
    sqlx::query(&crate::db::sql(
        "DELETE FROM sessions WHERE expires_at <= UTC_TIMESTAMP()",
    ))
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    sqlx::query(&crate::db::sql("INSERT INTO sessions (token_hash, user_id, expires_at) VALUES (?, ?, DATE_ADD(UTC_TIMESTAMP(), INTERVAL 1 DAY))"))
        .bind(token_hash(&token)).bind(id).execute(&mut *tx).await.map_err(internal)?;
    sqlx::query(&crate::db::sql(
        "UPDATE users SET last_login_at = UTC_TIMESTAMP() WHERE id = ?",
    ))
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    let user = fetch_user_in_transaction(&mut tx, id).await?;
    tx.commit().await.map_err(internal)?;
    let cookie = session_cookie(&token, state.secure_cookies, SESSION_SECONDS);
    Ok(([(header::SET_COOKIE, cookie)], Json(user)))
}

async fn fetch_user_in_transaction(
    tx: &mut sqlx::Transaction<'_, sqlx::MySql>,
    id: u64,
) -> ApiResult<User> {
    let row = sqlx::query(&crate::db::sql(&format!(
        "SELECT {USER_COLUMNS} FROM users WHERE id = ?"
    )))
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(internal)?;
    user_from_row(row)
}

fn new_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

fn session_cookie(token: &str, secure: bool, max_age: u64) -> String {
    format!(
        "ord_session={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{}",
        if secure { "; Secure" } else { "" }
    )
}

fn session_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .find_map(|(name, value)| {
            (name == "ord_session"
                && value.len() == 64
                && value.bytes().all(|c| c.is_ascii_hexdigit()))
            .then_some(value)
        })
}

struct AccountUpdate {
    username: String,
    email: String,
    current_password: String,
    new_password: String,
}

async fn update_account(
    state: &AppState,
    headers: &HeaderMap,
    input: AccountUpdate,
) -> ApiResult<String> {
    let Json(user) = me(State(state.clone()), headers.clone()).await?;
    let email = normalize_email(&input.email)?;
    if !valid_username(&input.username) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Username must be 3-32 letters, numbers, or underscores",
        ));
    }
    if !input.new_password.is_empty() {
        validate_registration(&Register {
            email: email.clone(),
            username: input.username.clone(),
            password: input.new_password.clone(),
        })?;
    }
    if input.current_password.is_empty() || input.current_password.len() > 128 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Enter your current password",
        ));
    }
    let old_hash: String = sqlx::query_scalar(&crate::db::sql(
        "SELECT password_hash FROM users WHERE id = ?",
    ))
    .bind(user.id)
    .fetch_one(&state.pool)
    .await
    .map_err(internal)?;
    let verified_hash = old_hash.clone();
    let permit = state
        .hashing
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "Try again later"))?;
    let hash = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let valid = PasswordHash::new(&verified_hash).is_ok_and(|hash| {
            Argon2::default()
                .verify_password(input.current_password.as_bytes(), &hash)
                .is_ok()
        });
        if !valid {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "Your current password is incorrect",
            ));
        }
        if input.new_password.is_empty() {
            Ok(verified_hash)
        } else {
            hash_password(&input.new_password)
        }
    })
    .await
    .map_err(internal)??;
    let mut tx = state.pool.begin().await.map_err(internal)?;
    let current_hash: Option<String> = sqlx::query_scalar(&crate::db::sql(
        "SELECT password_hash FROM users WHERE id = ? FOR UPDATE",
    ))
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal)?;
    if current_hash.as_deref() != Some(old_hash.as_str()) {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Your account changed. Refresh and try again",
        ));
    }
    let session_valid: Option<u64> = sqlx::query_scalar(&crate::db::sql("SELECT user_id FROM sessions WHERE token_hash = ? AND user_id = ? AND expires_at > UTC_TIMESTAMP() FOR UPDATE"))
        .bind(token_hash(session_token(headers).unwrap_or_default())).bind(user.id).fetch_optional(&mut *tx).await.map_err(internal)?;
    if session_valid.is_none() {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "Please sign in again"));
    }
    sqlx::query(&crate::db::sql(
        "UPDATE users SET username = ?, email = ?, password_hash = ? WHERE id = ?",
    ))
    .bind(input.username)
    .bind(email)
    .bind(hash)
    .bind(user.id)
    .execute(&mut *tx)
    .await
    .map_err(|error| {
        if error
            .as_database_error()
            .is_some_and(|error| error.is_unique_violation())
        {
            ApiError(
                StatusCode::CONFLICT,
                "Email or username is already registered",
            )
        } else {
            internal(error)
        }
    })?;
    sqlx::query(&crate::db::sql("DELETE FROM sessions WHERE user_id = ?"))
        .bind(user.id)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    let token = new_token();
    sqlx::query(&crate::db::sql("INSERT INTO sessions (token_hash, user_id, expires_at) VALUES (?, ?, DATE_ADD(UTC_TIMESTAMP(), INTERVAL 1 DAY))"))
        .bind(token_hash(&token)).bind(user.id).execute(&mut *tx).await.map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok(session_cookie(
        &token,
        state.secure_cookies,
        SESSION_SECONDS,
    ))
}

async fn me(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<User>> {
    let token = session_token(&headers).ok_or(ApiError(
        StatusCode::UNAUTHORIZED,
        "Authentication required",
    ))?;
    let row = sqlx::query(&crate::db::sql(&format!(
        "SELECT {USER_COLUMNS} FROM users JOIN sessions ON sessions.user_id = users.id
         WHERE sessions.token_hash = ? AND sessions.expires_at > UTC_TIMESTAMP()"
    )))
    .bind(token_hash(token))
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?
    .ok_or(ApiError(
        StatusCode::UNAUTHORIZED,
        "Authentication required",
    ))?;
    Ok(Json(user_from_row(row)?))
}

async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(_): Json<serde::de::IgnoredAny>,
) -> ApiResult<impl IntoResponse> {
    if let Some(token) = session_token(&headers) {
        sqlx::query(&crate::db::sql("DELETE FROM sessions WHERE token_hash = ?"))
            .bind(token_hash(token))
            .execute(&state.pool)
            .await
            .map_err(internal)?;
    }
    Ok((
        StatusCode::NO_CONTENT,
        [(
            header::SET_COOKIE,
            session_cookie("", state.secure_cookies, 0),
        )],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use serde_json::{Value, json};
    use sqlx::mysql::MySqlPoolOptions;
    use tower::ServiceExt;

    #[test]
    fn validates_and_normalizes_inputs() {
        assert_eq!(
            normalize_email(" Alice@Example.com ").ok().as_deref(),
            Some("alice@example.com")
        );
        for email in [
            "bad",
            "a@@example.com",
            "a@-example.com",
            "a b@example.com",
            ".a@example.com",
        ] {
            assert!(normalize_email(email).is_err());
        }
        let mut input = Register {
            email: "alice@example.com".into(),
            username: "alice_123".into(),
            password: "a long test password".into(),
        };
        assert!(validate_registration(&input).is_ok());
        input.password = "short".into();
        assert!(validate_registration(&input).is_err());
        input.password = "a".repeat(129);
        assert!(validate_registration(&input).is_err());
        input.password = "a long test password".into();
        input.username = "bad name".into();
        assert!(validate_registration(&input).is_err());
    }

    #[test]
    fn login_identifiers_accept_usernames_and_legacy_email_fields() {
        assert_eq!(
            normalize_identifier(" Alice_123 ").ok().as_deref(),
            Some("alice_123")
        );
        assert_eq!(
            normalize_identifier(" Alice@Example.com ").ok().as_deref(),
            Some("alice@example.com")
        );
        for invalid in [
            "",
            "a",
            "bad name",
            "bad@@example.com",
            "user' OR 1=1",
            &"a".repeat(255),
        ] {
            assert!(normalize_identifier(invalid).is_err());
        }
        for key in ["identifier", "email", "username"] {
            let login: Login = serde_json::from_value(
                serde_json::json!({key: "alice", "password": "test-password"}),
            )
            .unwrap();
            assert_eq!(login.identifier, "alice");
        }
        assert!(serde_json::from_value::<Login>(serde_json::json!({"identifier": "alice", "email": "alice@example.com", "password": "test-password"})).is_err());
    }

    #[test]
    fn passwords_are_salted_argon2id_hashes() {
        let first = hash_password("a long test password").ok().unwrap();
        let second = hash_password("a long test password").ok().unwrap();
        assert!(first.starts_with("$argon2id$"));
        assert_ne!(first, second);
        let hash = PasswordHash::new(&first).unwrap();
        assert!(
            Argon2::default()
                .verify_password(b"a long test password", &hash)
                .is_ok()
        );
        assert!(
            Argon2::default()
                .verify_password(b"wrong password", &hash)
                .is_err()
        );
    }

    #[test]
    fn session_cookie_and_token_validation() {
        let token = new_token();
        assert_eq!(token.len(), 64);
        assert_ne!(token, new_token());
        assert_eq!(token_hash(&token).len(), 32);
        let cookie = session_cookie(&token, true, SESSION_SECONDS);
        for flag in ["HttpOnly", "SameSite=Strict", "Secure", "Max-Age=86400"] {
            assert!(cookie.contains(flag));
        }
        assert!(!session_cookie(&token, false, 0).contains("Secure"));
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("other=value; ord_session={token}").parse().unwrap(),
        );
        assert_eq!(session_token(&headers), Some(token.as_str()));
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("ord_session=invalid"),
        );
        assert!(session_token(&headers).is_none());
    }

    async fn request(
        app: &Router,
        method: &str,
        path: &str,
        body: Value,
        cookie: Option<&str>,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = to_bytes(response.into_body(), 8192).await.unwrap();
        (
            status,
            headers,
            serde_json::from_slice(&body).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn rejects_invalid_requests_without_database_access() {
        let pool = MySqlPoolOptions::new()
            .connect_lazy("mysql://unused:unused@127.0.0.1:1/unused")
            .unwrap();
        let app = router(pool, true).await.unwrap();
        let (status, headers, _) = request(
            &app,
            "POST",
            "/ord-manage/auth/register",
            json!({"email":"bad", "username":"alice", "password":"a long test password"}),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            request(&app, "GET", "/ord-manage/auth/me", json!({}), None)
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ord-manage/auth/logout")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        for _ in 0..19 {
            request(
                &app,
                "POST",
                "/ord-manage/auth/login",
                json!({"email":"bad email", "password":"x"}),
                None,
            )
            .await;
        }
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/auth/login",
                json!({"email":"bad email", "password":"x"}),
                None
            )
            .await
            .0,
            StatusCode::TOO_MANY_REQUESTS
        );
    }

    #[tokio::test]
    #[ignore = "requires a dedicated MySQL database in TEST_DATABASE_URL"]
    async fn mysql_authentication_lifecycle() {
        let pool = MySqlPoolOptions::new()
            .connect(&std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required"))
            .await
            .unwrap();
        initialize(&pool).await.unwrap();
        let app = router(pool.clone(), true).await.unwrap();
        let username = format!("test_{}", &new_token()[..16]);
        let email = format!("{username}@example.com");
        let registration =
            json!({"email":email, "username":username, "password":"a long test password"});
        let (status, _, user) = request(
            &app,
            "POST",
            "/ord-manage/auth/register",
            registration.clone(),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert!(user.get("password_hash").is_none());
        assert!(user.get("password").is_none());
        assert!(user["registered_at"].as_str().unwrap().ends_with('Z'));
        assert!(user["last_login_at"].is_null());
        let id = user["id"].as_u64().unwrap();
        let stored_hash = sqlx::query_scalar::<_, String>(&crate::db::sql(
            "SELECT password_hash FROM users WHERE id = ?",
        ))
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(stored_hash.starts_with("$argon2id$"));
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/auth/register",
                registration,
                None
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        for attempt in [
            json!({"email":email, "password":"wrong password"}),
            json!({"email":"missing@example.com", "password":"wrong password"}),
        ] {
            let (status, _, body) =
                request(&app, "POST", "/ord-manage/auth/login", attempt, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(body["error"], "Invalid email/username or password");
        }
        let (status, headers, user) = request(
            &app,
            "POST",
            "/ord-manage/auth/login",
            json!({"email":email.to_uppercase(), "password":"a long test password"}),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(user["last_login_at"].is_string());
        let cookie = headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        assert_eq!(
            request(&app, "GET", "/ord-manage/auth/me", json!({}), Some(cookie))
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/auth/logout",
                json!({}),
                Some(cookie)
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            request(&app, "GET", "/ord-manage/auth/me", json!({}), Some(cookie))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        let (_, headers, _) = request(
            &app,
            "POST",
            "/ord-manage/auth/login",
            json!({"username":format!(" {} ", username.to_uppercase()), "password":"a long test password"}),
            None,
        )
        .await;
        let cookie = headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        sqlx::query(&crate::db::sql("UPDATE sessions SET expires_at = DATE_SUB(UTC_TIMESTAMP(), INTERVAL 1 DAY) WHERE user_id = ?")).bind(id).execute(&pool).await.unwrap();
        assert_eq!(
            request(&app, "GET", "/ord-manage/auth/me", json!({}), Some(cookie))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        sqlx::query(&crate::db::sql("DELETE FROM users WHERE id = ?"))
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
    }
}
