//! Workspace-activated native Forms bridge. No database or mail capabilities
//! are added to the WASM sandbox.
use super::*;
use crate::mail::MailService;
use axum::extract::{ConnectInfo, RawForm};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashSet},
    net::SocketAddr,
    sync::LazyLock,
    time::Duration,
};

#[path = "forms/admin.rs"]
mod admin;
#[path = "forms/model.rs"]
mod model;
#[path = "forms/public.rs"]
mod public;
#[path = "forms/recaptcha.rs"]
mod recaptcha;
use model::*;

const ID: &str = "ord-forms";
const ROOT: &str = "/ord-manage/forms";
const MAX_BODY: usize = 131_072;
const MAX_FIELDS: usize = 64;
static MAIL_SLOTS: LazyLock<tokio::sync::Semaphore> =
    LazyLock::new(|| tokio::sync::Semaphore::new(4));

pub(super) async fn initialize(pool: &MySqlPool) -> Result<(), sqlx::Error> {
    for statement in [
        "CREATE TABLE IF NOT EXISTS forms (
            id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
            workspace_id BIGINT UNSIGNED NOT NULL,
            name VARCHAR(120) CHARACTER SET utf8mb4 NOT NULL,
            status VARCHAR(16) CHARACTER SET ascii NOT NULL DEFAULT 'draft',
            revision BIGINT UNSIGNED NOT NULL DEFAULT 1,
            settings JSON NOT NULL,
            created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL,
            INDEX workspace_status (workspace_id, status),
            FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
        ) ENGINE=InnoDB",
        "CREATE TABLE IF NOT EXISTS form_fields (
            form_id BIGINT UNSIGNED NOT NULL,
            id CHAR(32) CHARACTER SET ascii NOT NULL,
            position INT UNSIGNED NOT NULL,
            definition JSON NOT NULL,
            PRIMARY KEY (form_id, id),
            FOREIGN KEY (form_id) REFERENCES forms(id) ON DELETE CASCADE
        ) ENGINE=InnoDB",
        "CREATE TABLE IF NOT EXISTS form_submissions (
            id CHAR(64) CHARACTER SET ascii NOT NULL PRIMARY KEY,
            workspace_id BIGINT UNSIGNED NOT NULL,
            form_id BIGINT UNSIGNED NOT NULL,
            form_name VARCHAR(120) CHARACTER SET utf8mb4 NOT NULL,
            snapshot JSON NOT NULL,
            search_text MEDIUMTEXT CHARACTER SET utf8mb4 NOT NULL,
            is_read TINYINT(1) NOT NULL DEFAULT 0,
            mail_status VARCHAR(24) CHARACTER SET ascii NOT NULL,
            created_at DATETIME NOT NULL,
            INDEX workspace_created (workspace_id, created_at),
            INDEX form_created (form_id, created_at),
            FOREIGN KEY (form_id) REFERENCES forms(id) ON DELETE CASCADE
        ) ENGINE=InnoDB",
        "CREATE TABLE IF NOT EXISTS form_settings (
            workspace_id BIGINT UNSIGNED NOT NULL PRIMARY KEY,
            retention_days INT UNSIGNED NOT NULL DEFAULT 90,
            FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
        ) ENGINE=InnoDB",
        "CREATE TABLE IF NOT EXISTS form_recaptcha (
            workspace_id BIGINT UNSIGNED NOT NULL PRIMARY KEY,
            site_key VARCHAR(128) CHARACTER SET ascii NOT NULL,
            secret_key VARCHAR(128) CHARACTER SET ascii NOT NULL,
            minimum_score TINYINT UNSIGNED NOT NULL DEFAULT 5,
            FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
        ) ENGINE=InnoDB",
        "CREATE TABLE IF NOT EXISTS form_tokens (
            token_hash BINARY(32) NOT NULL PRIMARY KEY,
            cookie_hash BINARY(32) NOT NULL,
            form_id BIGINT UNSIGNED NOT NULL,
            revision BIGINT UNSIGNED NOT NULL,
            created_at DATETIME NOT NULL, expires_at DATETIME NOT NULL,
            INDEX (expires_at),
            FOREIGN KEY (form_id) REFERENCES forms(id) ON DELETE CASCADE
        ) ENGINE=InnoDB",
        "CREATE TABLE IF NOT EXISTS form_rate_limits (
            key_hash BINARY(32) NOT NULL PRIMARY KEY,
            attempts INT UNSIGNED NOT NULL,
            expires_at DATETIME NOT NULL,
            INDEX (expires_at)
        ) ENGINE=InnoDB",
    ] {
        sqlx::query(&crate::db::sql(statement))
            .execute(pool)
            .await?;
    }
    Ok(())
}

async fn enabled(pool: &MySqlPool, workspace: u64) -> bool {
    active(pool, workspace)
        .await
        .iter()
        .any(|(p, _)| p.id == ID && p.native_forms)
}

async fn require(state: &AppState, headers: &HeaderMap) -> Result<Context, Response> {
    let ctx = context(state, headers).await?;
    if !enabled(&state.pool, ctx.workspace_id).await {
        return Err(failure(
            StatusCode::FORBIDDEN,
            "Activate Forms in Plugins first.",
        ));
    }
    Ok(ctx)
}

fn verify_admin(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &Context,
    values: &Values,
) -> Result<(), Response> {
    verify(state, headers, ctx, values)?;
    if values
        .get("workspace_id")
        .and_then(|v| v.parse::<u64>().ok())
        != Some(ctx.workspace_id)
    {
        return Err(failure(
            StatusCode::CONFLICT,
            "Your workspace changed. Reopen this page.",
        ));
    }
    Ok(())
}

fn database<T>(result: Result<T, sqlx::Error>) -> Result<T, Response> {
    result.map_err(|_| {
        failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not load or save forms.",
        )
    })
}

async fn load(pool: &MySqlPool, workspace: u64, id: u64) -> Result<FormDefinition, Response> {
    let row = database(sqlx::query(&crate::db::sql(
        "SELECT id, name, status, revision, CAST(settings AS CHAR) AS settings FROM forms WHERE workspace_id = ? AND id = ?",
    )).bind(workspace).bind(id).fetch_optional(pool).await)?
        .ok_or_else(|| StatusCode::NOT_FOUND.into_response())?;
    let fields = database(
        sqlx::query_scalar::<_, String>(&crate::db::sql(
            "SELECT CAST(definition AS CHAR) FROM form_fields WHERE form_id = ? ORDER BY position",
        ))
        .bind(id)
        .fetch_all(pool)
        .await,
    )?;
    let settings: FormSettings = serde_json::from_str(row.get("settings"))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    let site_key = if settings.recaptcha {
        recaptcha::settings(pool, workspace)
            .await?
            .map(|(key, _)| key)
    } else {
        None
    };
    Ok(FormDefinition {
        id: row.get("id"),
        name: row.get("name"),
        status: row.get("status"),
        revision: row.get("revision"),
        settings,
        site_key,
        fields: fields
            .iter()
            .map(|f| serde_json::from_str(f))
            .collect::<Result<_, _>>()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?,
    })
}

pub(super) async fn cleanup(pool: &MySqlPool) -> Result<(), sqlx::Error> {
    // Retention continues while the plugin is deactivated. Never log personal data.
    sqlx::query(&crate::db::sql(
        "DELETE s FROM form_submissions s LEFT JOIN form_settings c ON c.workspace_id = s.workspace_id
         WHERE s.created_at < TIMESTAMPADD(DAY, -COALESCE(c.retention_days, 90), UTC_TIMESTAMP())",
    )).execute(pool).await?;
    for table in ["form_tokens", "form_rate_limits"] {
        sqlx::query(&crate::db::sql(&format!(
            "DELETE FROM {table} WHERE expires_at < UTC_TIMESTAMP()"
        )))
        .execute(pool)
        .await?;
    }
    Ok(())
}

pub(in crate::auth) fn start_cleanup(pool: MySqlPool) {
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(Duration::from_secs(3600));
        loop {
            timer.tick().await;
            if cleanup(&pool).await.is_err() {
                eprintln!("Forms retention cleanup failed; will retry in one hour.");
            }
        }
    });
}

pub(in crate::auth) fn placeholder(id: &str) -> String {
    id.parse::<u64>()
        .ok()
        .filter(|id| *id > 0)
        .map(|id| format!("<!--ord-form:{id}-->"))
        .unwrap_or_default()
}

pub(in crate::auth) async fn embed(
    pool: &MySqlPool,
    workspace: u64,
    headers: &HeaderMap,
    secure: bool,
    page: String,
    peer: Option<SocketAddr>,
) -> Response {
    public::embed(pool, workspace, headers, secure, page, peer).await
}

pub(in crate::auth) async fn selector(pool: &MySqlPool, workspace: u64) -> String {
    if !enabled(pool, workspace).await {
        return String::new();
    }
    let rows = sqlx::query(&crate::db::sql(
        "SELECT id, name, status FROM forms WHERE workspace_id = ? ORDER BY name LIMIT 500",
    ))
    .bind(workspace)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let mut options = String::from("<option value=\"\">Choose a form</option>");
    for row in rows {
        options.push_str(&format!(
            "<option value=\"{}\">{} ({})</option>",
            row.get::<u64, _>("id"),
            web::escape(row.get("name")),
            web::escape(row.get("status"))
        ));
    }
    format!(r#"<template data-ord-form-options>{options}</template>"#)
}

pub(super) use admin::{save_settings, settings_page};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(ROOT, get(admin::list))
        .route("/ord-manage/forms/new", get(admin::new).post(admin::create))
        .route(
            "/ord-manage/forms/{id}/edit",
            get(admin::edit).post(admin::update),
        )
        .route("/ord-manage/forms/{id}/action", post(admin::action))
        .route("/ord-manage/forms/submissions", get(admin::submissions))
        .route("/ord-manage/forms/submissions/export", get(admin::export))
        .route(
            "/ord-manage/forms/submissions/{id}",
            get(admin::submission).post(admin::submission_action),
        )
        .route(
            "/ord-forms/{workspace}/{id}",
            get(public::view).post(public::submit),
        )
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .route(
            "/assets/forms-builder.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../assets/js/forms-builder.js"),
                )
            }),
        )
        .route(
            "/assets/forms.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../assets/js/forms.js"),
                )
            }),
        )
        .route(
            "/assets/forms.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../assets/css/forms.css"),
                )
            }),
        )
}

#[cfg(test)]
#[path = "forms/tests.rs"]
mod tests;
