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
    let status = updates::status();
    let requirements = updates::configuration().and_then(|_| {
        if let Some(release) = &status.release
            && updates::newer(&release.version)
            && !updates::active(&status)
            && updates::release_files(release).is_ok()
        {
            updates::extension_support(release)?;
        }
        Ok(())
    });
    render(
        status,
        token,
        error,
        requirements.err().map(|e| e.to_string()),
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
        .map_or("—", |release| release.version.as_str());
    let available = status
        .release
        .as_ref()
        .is_some_and(|release| updates::newer(&release.version));
    let active = updates::active(&status);
    let incomplete = available
        && !active
        && status
            .release
            .as_ref()
            .is_some_and(|r| updates::release_files(r).is_err());
    let ready = available && !incomplete && requirements.is_none() && !active;
    let availability = if status.phase == "recovery_required" {
        "Needs attention"
    } else if active {
        "Updating"
    } else if incomplete {
        "Release incomplete"
    } else if available {
        "Update available"
    } else if status.release.is_some() {
        "Up to date"
    } else {
        "Not checked"
    };
    let badge = if active || available {
        " update-badge-accent"
    } else {
        ""
    };
    let checked = status
        .last_checked
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds as i64, 0))
        .map(|date| date.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| "Never".into());
    let error = error.or(status.error.as_deref()).or_else(|| {
        matches!(status.phase.as_str(), "failed" | "recovery_required")
            .then_some(status.message.as_str())
    });
    let feedback = if let Some(error) = error {
        format!(
            r#"<div class="update-alert update-alert-error" role="alert">{}</div>"#,
            escape(error)
        )
    } else if !matches!(status.phase.as_str(), "idle" | "checked" | "") {
        format!(
            r#"<div class="update-alert" role="status" aria-live="polite">{}</div>"#,
            escape(&status.message)
        )
    } else {
        String::new()
    };
    let notes = status.release.as_ref().map_or(String::new(), |release| {
        let date = chrono::DateTime::parse_from_rfc3339(&release.published_at)
            .map(|date| date.format("%d %b %Y").to_string()).unwrap_or_else(|_| release.published_at.clone());
        let notes = if release.notes.trim().is_empty() { "No release notes provided." } else { &release.notes };
        format!(r#"<section class="card update-notes"><h2>Release notes</h2><p class="update-meta">Released {}</p><pre class="update-release-notes">{}</pre></section>"#, escape(&date), escape(notes))
    });
    let setup = if incomplete {
        format!(
            r#"<div class="update-alert update-alert-info" role="status">Ord {} does not have a complete download for {}. Check for updates again after the release files are published.</div>"#,
            escape(latest),
            updates::TARGET
        )
    } else {
        requirements.as_ref().map_or(String::new(), |message| {
            format!(
                r#"<div class="update-alert update-alert-info"><strong>Updates need a quick setup</strong><br>{}</div>"#,
                escape(message)
            )
        })
    };
    let job = status.job.as_ref().map_or(String::new(), |job| {
        format!(r#"<p class="update-note">Recovery files: <code>{}</code><br>Keep these private; backups contain the full database.</p>"#, escape(&job.display().to_string()))
    });
    let install = if ready {
        format!(
            r##"<form class="update-install-form" method="post" action="/ord-manage/updates/install" hx-post="/ord-manage/updates/install" hx-target="#update-panel" hx-swap="outerHTML" hx-disabled-elt="find button"><input type="hidden" name="csrf" value="{token}"><p class="update-note">Ord will briefly go offline. Your content, settings, themes, plugins, and media stay in place.</p><label class="update-confirm"><input type="checkbox" name="confirm" value="yes" required><span>I have an independent backup and approve this update and database recovery if needed.</span></label><button class="site-action" type="submit">Install update</button></form>"##
        )
    } else {
        String::new()
    };
    let unavailable_install = if ready {
        ""
    } else {
        r#"<button class="secondary" type="button" disabled>Install update</button>"#
    };
    let poll = if active {
        r#" hx-get="/ord-manage/updates/status" hx-trigger="every 5s" hx-swap="outerHTML""#
    } else {
        ""
    };
    let check_disabled = if active { " disabled" } else { "" };
    format!(
        r##"<div id="update-panel"{poll}>
<section class="card update-card" aria-labelledby="update-card-title"><header class="update-card-heading"><div><h2 id="update-card-title">Ord core</h2><p>Keep your installation up to date.</p></div><span class="update-badge{badge}">{availability}</span></header>
<dl class="update-versions"><div><dt>Current version</dt><dd>{}</dd></div><div><dt>Latest stable version</dt><dd>{}</dd></div></dl>
{feedback}{setup}<div class="update-actions"><form method="post" action="/ord-manage/updates/check" hx-post="/ord-manage/updates/check" hx-target="#update-panel" hx-swap="outerHTML" hx-disabled-elt="find button"><input type="hidden" name="csrf" value="{token}"><button class="site-action" type="submit"{check_disabled}>Check for updates</button></form>{unavailable_install}</div><p class="update-meta">Last checked: {checked}</p>{install}</section>
<details class="update-details"><summary>Technical details</summary><div><p class="update-note">Built for: <code>{}</code></p>{job}</div></details>{notes}</div>"##,
        updates::VERSION,
        escape(latest),
        updates::TARGET
    )
}

async fn page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let user = match authenticated_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let token = web::csrf_token(&headers, state.secure_cookies);
    page_response(&state, &user, &token, None).await
}

async fn page_response(
    state: &AppState,
    user: &User,
    token: &str,
    error: Option<&str>,
) -> Response {
    let body = format!(
        r#"<section class="dashboard updates-page"><div class="dashboard-heading"><div><p class="eyebrow">SYSTEM</p><h1>Updates</h1><p class="intro">Manage your Ord version.</p></div></div>{}</section>"#,
        panel(token, error)
    );
    let content = web::workspace_content(state, user, token, "Updates", &body).await;
    (
        [(
            header::SET_COOKIE,
            web::csrf_cookie(token, state.secure_cookies),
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

async fn action_response(
    state: &AppState,
    user: &User,
    headers: &HeaderMap,
    token: &str,
    error: Option<&str>,
    status: StatusCode,
) -> Response {
    let response = if web::is_htmx(headers) {
        Html(panel(token, error)).into_response()
    } else {
        page_response(state, user, token, error).await
    };
    (status, response).into_response()
}

async fn action(state: AppState, headers: HeaderMap, input: Action, install: bool) -> Response {
    let user = match authenticated_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    if !web::valid_csrf(&headers, &input.csrf, state.secure_cookies) {
        return (
            StatusCode::FORBIDDEN,
            "Invalid CSRF token; refresh and try again",
        )
            .into_response();
    }
    if install && input.confirm.as_deref() != Some("yes") {
        return action_response(
            &state,
            &user,
            &headers,
            &input.csrf,
            Some("Confirm the update and recovery first."),
            StatusCode::BAD_REQUEST,
        )
        .await;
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
    action_response(
        &state,
        &user,
        &headers,
        &input.csrf,
        error.as_deref(),
        if error.is_some() {
            StatusCode::CONFLICT
        } else {
            StatusCode::OK
        },
    )
    .await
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
        let assets: Vec<_> = ["", ".json", ".sig"]
            .iter()
            .map(|suffix| {
                let name = format!("ord-{}{suffix}", updates::TARGET);
                updates::Asset {
                    browser_download_url: format!(
                        "https://github.com/ShahiemS/ord/releases/download/v{next}/{name}"
                    ),
                    name,
                    state: "uploaded".into(),
                    size: 12,
                }
            })
            .collect();
        for index in 0..3 {
            let mut partial = assets.clone();
            partial.remove(index);
            status.release.as_mut().unwrap().assets = partial;
            let html = render(status.clone(), "test-token", None, None);
            assert!(html.contains("Release incomplete"));
            assert!(html.contains("disabled>Install update"));
            assert!(!html.contains("update-install-form"));
        }
        for issue in ["empty", "uploading", "wrong url"] {
            let mut files = assets.clone();
            match issue {
                "empty" => files[0].size = 0,
                "uploading" => files[1].state = "starter".into(),
                _ => files[2].browser_download_url.push_str(".bad"),
            }
            status.release.as_mut().unwrap().assets = files;
            assert!(
                render(status.clone(), "test-token", None, None).contains("Release incomplete")
            );
        }
        status.release.as_mut().unwrap().assets = assets;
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
        assert!(html.contains("type=\"button\" disabled>Install update"));
        assert!(html.contains("type=\"submit\" disabled>Check for updates"));
    }

    #[test]
    fn initial_view_is_compact_and_hides_install_confirmation_until_ready() {
        let html = render(
            updates::Status {
                phase: "idle".into(),
                ..updates::Status::default()
            },
            "test-token",
            None,
            Some("Set ORD_UPDATE_MODE=standalone".into()),
        );
        assert!(html.contains("class=\"update-versions\""));
        assert!(html.contains(">Not checked</span>"));
        assert!(html.contains("Updates need a quick setup"));
        assert!(html.contains("Set ORD_UPDATE_MODE=standalone"));
        assert!(
            html.contains("<details class=\"update-details\"><summary>Technical details</summary>")
        );
        assert!(!html.contains("name=\"confirm\""));
        assert!(!html.contains(">idle<"));
        let styles = include_str!("../assets/css/styles.css");
        assert!(
            styles.contains(".update-confirm input[type=checkbox] { flex: 0 0 18px; width: 18px;")
        );
    }

    #[tokio::test]
    async fn non_htmx_errors_keep_the_admin_document_and_navigation() {
        let pool = MySqlPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(5))
            .connect_lazy("mysql://unused:unused@127.0.0.1:1/unused")
            .unwrap();
        let state = AppState {
            pool,
            secure_cookies: false,
            dummy_hash: String::new(),
            hashing: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            attempts: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
        };
        let user = User {
            id: 1,
            email: "member@example.com".into(),
            username: "member".into(),
            registered_at: String::new(),
            last_login_at: None,
        };
        for htmx in [false, true] {
            let mut headers = HeaderMap::new();
            if htmx {
                headers.insert("hx-request", "true".parse().unwrap());
            }
            let response = action_response(
                &state,
                &user,
                &headers,
                "test-token",
                Some("Test failure"),
                StatusCode::CONFLICT,
            )
            .await;
            assert_eq!(response.status(), StatusCode::CONFLICT);
            let bytes = axum::body::to_bytes(response.into_body(), 131072)
                .await
                .unwrap();
            let html = String::from_utf8(bytes.to_vec()).unwrap();
            assert_eq!(html.contains("<!doctype html>"), !htmx);
            assert_eq!(html.contains("id=\"dashboard-sidebar\""), !htmx);
            assert!(html.contains("Test failure"));
            assert!(html.contains("id=\"update-panel\""));
        }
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
