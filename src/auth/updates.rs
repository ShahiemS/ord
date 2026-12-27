use super::{AppState, User, web};
use crate::updates;
use axum::{
    Form, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/ord-manage/updates", get(page))
        .route("/ord-manage/updates/status", get(progress))
        .route("/ord-manage/updates/check", post(check))
        .route("/ord-manage/updates/install", post(install))
}

async fn authenticated_user(state: &AppState, headers: &HeaderMap) -> Result<User, Response> {
    super::me(State(state.clone()), headers.clone())
        .await
        .map(|axum::Json(user)| user)
        .map_err(IntoResponse::into_response)
}

fn panel(token: &str, error: Option<&str>) -> String {
    render(
        updates::status(),
        token,
        error,
        updates::configuration()
            .err()
            .map(|error| error.to_string()),
    )
}

fn render(
    status: updates::Status,
    token: &str,
    error: Option<&str>,
    requirements: Option<String>,
) -> String {
    let escape = web::escape;
    let latest = status
        .release
        .as_ref()
        .map_or("Not checked", |release| release.version.as_str());
    let available = status
        .release
        .as_ref()
        .is_some_and(|release| updates::newer(&release.version));
    let availability = if available {
        "Update available"
    } else if status.release.is_some() {
        "Up to date"
    } else {
        "Unknown"
    };
    let checked = status
        .last_checked
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds as i64, 0))
        .map(|date| date.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| "Never".into());
    let notes = status.release.as_ref().map_or(String::new(), |release| format!(
        r#"<section class="card mt-6"><h2>Release notes</h2><p class="field-hint">Released {}</p><pre class="update-release-notes">{}</pre></section>"#,
        escape(&release.published_at), escape(&release.notes)
    ));
    let disabled = if available
        && requirements.is_none()
        && matches!(
            status.phase.as_str(),
            "checked" | "failed" | "complete" | "rolled_back"
        ) {
        ""
    } else {
        " disabled"
    };
    let blocker = requirements.map_or(String::new(), |error| {
        format!(
            r#"<p class="field-hint">Installation unavailable: {}</p>"#,
            escape(&error)
        )
    });
    let error = error
        .or(status.error.as_deref())
        .map_or(String::new(), |error| {
            format!(
                r#"<p class="form-error" role="alert">{}</p>"#,
                escape(error)
            )
        });
    let job = status.job.as_ref().map_or(String::new(), |job| format!(r#"<p class="field-hint">Recovery files: <code>{}</code>. Keep these private; the backup contains the full database.</p>"#, escape(&job.display().to_string())));
    let poll = if updates::active(&status) {
        r#" hx-get="/ord-manage/updates/status" hx-trigger="every 5s" hx-swap="outerHTML""#
    } else {
        ""
    };
    let check_disabled = if updates::active(&status) {
        " disabled"
    } else {
        ""
    };
    format!(
        r##"<div id="update-panel"{poll}>
{error}<section class="card profile"><h2>Ord core</h2><dl><dt>Current version</dt><dd>{}</dd><dt>Latest stable version</dt><dd>{}</dd><dt>Availability</dt><dd>{availability}</dd><dt>Last checked</dt><dd>{checked}</dd><dt>Platform</dt><dd>{}</dd></dl>
<div role="status" aria-live="polite"><strong>{}</strong><p>{}</p></div>{blocker}{job}
<form method="post" action="/ord-manage/updates/check" hx-post="/ord-manage/updates/check" hx-target="#update-panel" hx-swap="outerHTML" hx-disabled-elt="find button"><input type="hidden" name="csrf" value="{token}"><button class="site-action mt-4" type="submit"{check_disabled}>Check for updates</button></form>
<form method="post" action="/ord-manage/updates/install" hx-post="/ord-manage/updates/install" hx-target="#update-panel" hx-swap="outerHTML" hx-disabled-elt="find button"><input type="hidden" name="csrf" value="{token}"><p class="field-hint">Installation temporarily stops Ord; this page may briefly lose connection during restart. The updater verifies the release, backs up the binary and dedicated database, and restores them if startup fails. Themes, plugins, media, and configuration are not replaced.</p><label><input type="checkbox" name="confirm" value="yes" required{disabled}> I have an independent backup and approve this update and database recovery if needed.</label><br><button class="site-action mt-4" type="submit"{disabled}>Install update</button></form></section>{notes}</div>"##,
        updates::VERSION,
        escape(latest),
        updates::TARGET,
        escape(&status.phase),
        escape(&status.message)
    )
}

async fn page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let user = match authenticated_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let token = web::csrf_token(&headers, state.secure_cookies);
    let body = format!(
        r#"<section class="dashboard"><div class="dashboard-heading"><div><p class="eyebrow">SYSTEM</p><h1>Updates</h1><p class="intro">Manually manage trusted Ord core releases.</p></div></div>{}</section>"#,
        panel(&token, None)
    );
    let content = web::workspace_content(&state, &user, &token, "Updates", &body).await;
    (
        [(
            header::SET_COOKIE,
            web::csrf_cookie(&token, state.secure_cookies),
        )],
        Html(web::document("Updates", "workspace-page", &content)),
    )
        .into_response()
}

async fn progress(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(response) = authenticated_user(&state, &headers).await {
        return response;
    }
    Html(panel(
        &web::csrf_token(&headers, state.secure_cookies),
        None,
    ))
    .into_response()
}

#[derive(Deserialize)]
struct Action {
    csrf: String,
    confirm: Option<String>,
}

async fn action(state: AppState, headers: HeaderMap, input: Action, install: bool) -> Response {
    if let Err(response) = authenticated_user(&state, &headers).await {
        return response;
    }
    if !web::valid_csrf(&headers, &input.csrf, state.secure_cookies) {
        return (
            StatusCode::FORBIDDEN,
            "Invalid CSRF token; refresh and try again",
        )
            .into_response();
    }
    if install && input.confirm.as_deref() != Some("yes") {
        return (
            StatusCode::BAD_REQUEST,
            Html(panel(
                &input.csrf,
                Some("Confirm the update and recovery first."),
            )),
        )
            .into_response();
    }
    let result = if install {
        updates::begin().await
    } else {
        tokio::task::spawn_blocking(updates::check)
            .await
            .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { Box::new(error) })
            .and_then(|result| result.map(|_| ()))
    };
    if !web::is_htmx(&headers) && result.is_ok() {
        return web::redirect(&headers, "/ord-manage/updates");
    }
    let error = result.err().map(|error| error.to_string());
    (
        if error.is_some() {
            StatusCode::CONFLICT
        } else {
            StatusCode::OK
        },
        Html(panel(&input.csrf, error.as_deref())),
    )
        .into_response()
}

async fn check(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(input): Form<Action>,
) -> Response {
    action(state, headers, input, false).await
}
async fn install(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(input): Form<Action>,
) -> Response {
    action(state, headers, input, true).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use sqlx::mysql::MySqlPoolOptions;
    use tower::ServiceExt;

    #[test]
    fn release_notes_are_escaped_and_polling_only_runs_during_an_update() {
        let next = format!(
            "{}.0.0",
            semver::Version::parse(updates::VERSION).unwrap().major + 1
        );
        let mut status = updates::Status {
            phase: "checked".into(),
            last_checked: Some(0),
            release: Some(updates::Release {
                version: next.clone(),
                notes: "<script>unsafe</script>".into(),
                published_at: "2026-12-27T00:00:00Z".into(),
                tag: format!("v{next}"),
                assets: vec![],
            }),
            ..updates::Status::default()
        };
        let html = render(status.clone(), "test-token", None, None);
        assert!(html.contains("Update available"));
        assert!(html.contains("1970-01-01 00:00:00 UTC"));
        assert!(html.contains("&lt;script&gt;unsafe&lt;/script&gt;"));
        assert!(!html.contains("<script>unsafe"));
        assert!(!html.contains("hx-trigger=\"every 5s\""));
        assert!(html.contains("type=\"submit\">Install update"));
        status.phase = "installing".into();
        let html = render(status, "test-token", None, None);
        assert!(html.contains("hx-trigger=\"every 5s\""));
        assert!(html.contains("type=\"submit\" disabled>Install update"));
        assert!(html.contains("type=\"submit\" disabled>Check for updates"));
    }

    #[tokio::test]
    async fn every_update_endpoint_requires_authentication() {
        let pool = MySqlPoolOptions::new()
            .connect_lazy("mysql://unused:unused@127.0.0.1:1/unused")
            .unwrap();
        let app = super::super::router(pool, true).await.unwrap();
        for (method, path) in [
            ("GET", "/ord-manage/updates"),
            ("GET", "/ord-manage/updates/status"),
            ("POST", "/ord-manage/updates/check"),
            ("POST", "/ord-manage/updates/install"),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                        .body(Body::from(if method == "POST" {
                            "csrf=invalid&confirm=yes"
                        } else {
                            ""
                        }))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {path}"
            );
        }
    }
}
