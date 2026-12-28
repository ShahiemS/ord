use super::{AppState, User, permalinks, web};
use axum::{
    Json, Router,
    extract::{Multipart, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use image::{ImageFormat, ImageReader, Limits};
use sqlx::{MySqlPool, Row};
use std::{
    collections::{HashMap, HashSet},
    io::Cursor,
};

const MAX_FAVICON: usize = 65536;
pub(super) const DATE_FORMATS: &[(&str, &str, &str)] = &[
    ("ymd", "2026-12-26 (YYYY-MM-DD)", "%Y-%m-%d"),
    ("dmy_dash", "26-12-2026 (DD-MM-YYYY)", "%d-%m-%Y"),
    ("dmy_slash", "26/12/2026 (DD/MM/YYYY)", "%d/%m/%Y"),
    ("mdy_slash", "12/26/2026 (MM/DD/YYYY)", "%m/%d/%Y"),
    ("day_month", "26 December 2026", "%d %B %Y"),
    ("month_day", "December 26, 2026", "%B %d, %Y"),
];
pub(super) const TIME_FORMATS: &[(&str, &str, &str)] = &[
    ("24h", "24-hour: 13:45", "%H:%M"),
    ("12h", "12-hour: 1:45 PM", "%-I:%M %p"),
    ("24h_seconds", "24-hour with seconds: 13:45:30", "%H:%M:%S"),
    (
        "12h_seconds",
        "12-hour with seconds: 1:45:30 PM",
        "%-I:%M:%S %p",
    ),
];
const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("nl", "Nederlands"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("es", "Español"),
    ("it", "Italiano"),
    ("pt", "Português"),
    ("pl", "Polski"),
    ("tr", "Türkçe"),
    ("ar", "العربية"),
    ("zh", "中文"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("hi", "हिन्दी"),
    ("uk", "Українська"),
    ("sv", "Svenska"),
    ("da", "Dansk"),
    ("no", "Norsk"),
    ("fi", "Suomi"),
    ("id", "Bahasa Indonesia"),
];

pub(super) async fn initialize(pool: &MySqlPool) -> Result<(), sqlx::Error> {
    sqlx::query(&crate::db::sql(
        "CREATE TABLE IF NOT EXISTS workspaces (
        id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
        owner_id BIGINT UNSIGNED NOT NULL,
        domain VARCHAR(253) CHARACTER SET ascii COLLATE ascii_general_ci NOT NULL,
        site_title VARCHAR(120) CHARACTER SET utf8mb4 NOT NULL,
        timezone VARCHAR(64) CHARACTER SET ascii NOT NULL,
        date_format VARCHAR(24) CHARACTER SET ascii NOT NULL DEFAULT 'ymd',
        time_format VARCHAR(24) CHARACTER SET ascii NOT NULL DEFAULT '24h',
        site_language VARCHAR(16) CHARACTER SET ascii NOT NULL,
        noindex TINYINT(1) NOT NULL DEFAULT 0,
        favicon MEDIUMBLOB NULL,
        created_at DATETIME NOT NULL,
        UNIQUE KEY owner_domain (owner_id, domain),
        FOREIGN KEY (owner_id) REFERENCES users(id) ON DELETE CASCADE
    ) ENGINE=InnoDB",
    ))
    .execute(pool)
    .await?;
    for (column, statement) in [
        (
            "date_format",
            "ALTER TABLE workspaces ADD COLUMN date_format VARCHAR(24) CHARACTER SET ascii NOT NULL DEFAULT 'ymd'",
        ),
        (
            "time_format",
            "ALTER TABLE workspaces ADD COLUMN time_format VARCHAR(24) CHARACTER SET ascii NOT NULL DEFAULT '24h'",
        ),
        (
            "noindex",
            "ALTER TABLE workspaces ADD COLUMN noindex TINYINT(1) NOT NULL DEFAULT 0",
        ),
    ] {
        let exists: i64 = sqlx::query_scalar(&crate::db::sql("SELECT COUNT(*) FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = 'workspaces' AND COLUMN_NAME = ?"))
            .bind(column).fetch_one(pool).await?;
        if exists == 0
            && let Err(error) = sqlx::query(&crate::db::sql(statement)).execute(pool).await
            && !error
                .as_database_error()
                .and_then(|error| error.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>())
                .is_some_and(|error| error.number() == 1060)
        {
            return Err(error);
        }
    }
    Ok(())
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/ord-manage/workspaces", get(list))
        .route("/ord-manage/workspaces/new", get(new_workspace))
        .route("/ord-manage/workspaces/{id}", get(show))
        .route("/ord-manage/workspaces/{id}/edit", get(edit_page))
        .route("/ord-manage/workspaces/{id}/favicon", get(favicon))
}

pub(super) struct WorkspaceSummary {
    pub(super) id: u64,
    pub(super) title: String,
    pub(super) domain: String,
    pub(super) has_icon: bool,
}

pub(super) async fn current_workspace(state: &AppState, user_id: u64) -> Option<WorkspaceSummary> {
    sqlx::query(&crate::db::sql("SELECT w.id, w.site_title, w.domain, w.favicon IS NOT NULL AS has_icon FROM workspaces w JOIN users u ON u.current_workspace_id = w.id WHERE u.id = ? AND w.owner_id = ?"))
        .bind(user_id)
        .bind(user_id)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten()
        .map(|row| WorkspaceSummary {
            id: row.get("id"),
            title: row.get("site_title"),
            domain: row.get("domain"),
            has_icon: row.get::<i32, _>("has_icon") != 0,
        })
}

async fn set_current_workspace(state: &AppState, user_id: u64, workspace_id: Option<u64>) -> bool {
    sqlx::query(&crate::db::sql(
        "UPDATE users SET current_workspace_id = ? WHERE id = ?",
    ))
    .bind(workspace_id)
    .bind(user_id)
    .execute(&state.pool)
    .await
    .is_ok()
}

#[derive(Default)]
struct SiteInput {
    workspace_id: Option<u64>,
    domain: String,
    site_title: String,
    homepage_entry_id: Option<u64>,
    timezone: String,
    date_format: String,
    time_format: String,
    site_language: String,
    noindex: bool,
}

impl SiteInput {
    fn defaults() -> Self {
        Self {
            timezone: "UTC".into(),
            date_format: "ymd".into(),
            time_format: "24h".into(),
            site_language: "en".into(),
            ..Self::default()
        }
    }

    fn validate(&mut self) -> Result<(), &'static str> {
        self.domain = self
            .domain
            .trim()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        self.site_title = self.site_title.trim().to_owned();
        let valid_domain = self.domain.len() <= 253
            && self.domain.contains('.')
            && self.domain.parse::<std::net::IpAddr>().is_err()
            && self.domain.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            });
        if !valid_domain {
            return Err(
                "Enter a domain such as example.com, without https://, a port, or a path. Use punycode for international domains.",
            );
        }
        if self.site_title.is_empty()
            || self.site_title.chars().count() > 120
            || self.site_title.chars().any(char::is_control)
        {
            return Err("Site title must contain 1–120 characters without control characters.");
        }
        if self.timezone.len() > 64 || self.timezone.parse::<chrono_tz::Tz>().is_err() {
            return Err("Choose a valid IANA timezone.");
        }
        if !DATE_FORMATS
            .iter()
            .any(|(key, _, _)| *key == self.date_format)
        {
            return Err("Choose a supported date format.");
        }
        if !TIME_FORMATS
            .iter()
            .any(|(key, _, _)| *key == self.time_format)
        {
            return Err("Choose a supported time format.");
        }
        if !LANGUAGES
            .iter()
            .any(|(code, _)| *code == self.site_language)
        {
            return Err("Choose a supported site language.");
        }
        Ok(())
    }
}

fn normalize_favicon(bytes: Vec<u8>) -> Result<Vec<u8>, &'static str> {
    if bytes.len() > MAX_FAVICON {
        return Err("Favicon must be 64 KB or smaller.");
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "Invalid favicon file.")?;
    if !matches!(reader.format(), Some(ImageFormat::Png | ImageFormat::Ico)) {
        return Err("Upload a PNG or ICO favicon.");
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(256);
    limits.max_image_height = Some(256);
    limits.max_alloc = Some(4 * 1024 * 1024);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|_| "Invalid favicon. Use a PNG or ICO no larger than 256 × 256 pixels.")?;
    if image.width() == 0 || image.height() == 0 {
        return Err("Invalid favicon dimensions.");
    }
    let mut output = Cursor::new(Vec::new());
    image
        .write_to(&mut output, ImageFormat::Png)
        .map_err(|_| "Could not process the favicon.")?;
    let output = output.into_inner();
    if output.len() > 262144 {
        return Err("The processed favicon is too large.");
    }
    Ok(output)
}

async fn authenticated(state: &AppState, headers: &HeaderMap) -> Result<User, Response> {
    match super::me(State(state.clone()), headers.clone()).await {
        Ok(Json(user)) => Ok(user),
        Err(error) if error.0 == StatusCode::UNAUTHORIZED => {
            Err(web::redirect(headers, "/ord-manage/login"))
        }
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR.into_response()),
    }
}

async fn render(
    state: &AppState,
    headers: &HeaderMap,
    user: &User,
    title: &str,
    body: &str,
    status: StatusCode,
) -> Response {
    let token = web::csrf_token(headers, state.secure_cookies);
    let content = web::workspace_content(state, user, &token, title, body).await;
    (
        status,
        [(
            header::SET_COOKIE,
            web::csrf_cookie(&token, state.secure_cookies),
        )],
        Html(web::document(title, "workspace-page", &content)),
    )
        .into_response()
}

fn format_options(options: &[(&str, &str, &str)], selected: &str) -> String {
    options
        .iter()
        .map(|(key, label, _)| {
            format!(
                r#"<option value="{}"{}>{}</option>"#,
                web::escape(key),
                if *key == selected { " selected" } else { "" },
                web::escape(label)
            )
        })
        .collect()
}

async fn homepage_options(pool: &MySqlPool, workspace_id: u64) -> Vec<(u64, String)> {
    sqlx::query(&crate::db::sql("SELECT e.id, e.title, t.name AS collection, t.permalink_pattern, t.permalink_slash, e.slug FROM content_entries e JOIN content_types t ON t.id = e.content_type_id WHERE t.workspace_id = ? AND e.status = 'published' ORDER BY t.name, e.title, e.id"))
        .bind(workspace_id)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|row| {
            let path = row
                .get::<Option<&str>, _>("permalink_pattern")
                .zip(row.get::<Option<&str>, _>("slug"))
                .and_then(|(pattern, slug)| {
                    permalinks::entry_url(
                        pattern,
                        slug,
                        row.get::<i32, _>("permalink_slash") != 0,
                    )
                });
            let label = format!(
                "{} — {}{}",
                row.get::<&str, _>("collection"),
                row.get::<&str, _>("title"),
                path.map(|path| format!(" ({path})")).unwrap_or_default()
            );
            (row.get("id"), label)
        })
        .collect()
}

fn form(
    input: &SiteInput,
    token: &str,
    error: Option<&str>,
    homepages: &[(u64, String)],
) -> String {
    let domain = web::escape(&input.domain);
    let title = web::escape(&input.site_title);
    let action = input.workspace_id.map_or_else(
        || "/ord-manage/workspaces/new".into(),
        |id| format!("/ord-manage/workspaces/{id}/edit"),
    );
    let (eyebrow, heading, intro, submit, favicon_hint) = if input.workspace_id.is_some() {
        (
            "SITE SETTINGS",
            "Edit workspace",
            "Update this site’s settings. Domain changes also change public URLs; configure DNS, HTTPS, and hosting separately.",
            "Save changes",
            " Leave blank to keep the current favicon.",
        )
    } else {
        (
            "NEW SITE",
            "Add workspace",
            "Add a site to your CMS. Hosting and DNS are configured separately.",
            "Create workspace",
            "",
        )
    };
    let error = error
        .map(|text| {
            format!(
                r#"<p class="message error" role="alert">{}</p>"#,
                web::escape(text)
            )
        })
        .unwrap_or_default();
    let timezones = chrono_tz::TZ_VARIANTS
        .iter()
        .map(|zone| {
            let name = zone.name();
            format!(
                r#"<option value="{name}"{}>{name}</option>"#,
                if name == input.timezone {
                    " selected"
                } else {
                    ""
                }
            )
        })
        .collect::<String>();
    let noindex = if input.noindex { " checked" } else { "" };
    let homepage = homepages
        .iter()
        .map(|(id, label)| {
            format!(
                r#"<option value="{id}"{}>{}</option>"#,
                if Some(*id) == input.homepage_entry_id {
                    " selected"
                } else {
                    ""
                },
                web::escape(label)
            )
        })
        .collect::<String>();
    let date_formats = format_options(DATE_FORMATS, &input.date_format);
    let time_formats = format_options(TIME_FORMATS, &input.time_format);
    let languages = LANGUAGES
        .iter()
        .map(|(code, name)| {
            format!(
                r#"<option value="{code}"{}>{name}</option>"#,
                if *code == input.site_language {
                    " selected"
                } else {
                    ""
                }
            )
        })
        .collect::<String>();
    format!(
        r##"<section class="card w-full" id="workspace-form" aria-labelledby="site-heading"><p class="eyebrow">{eyebrow}</p><h1 id="site-heading">{heading}</h1><p class="intro">{intro}</p>{error}<form method="post" action="{action}" enctype="multipart/form-data" hx-post="{action}" hx-encoding="multipart/form-data" hx-target="#workspace-form" hx-swap="outerHTML" hx-disabled-elt="find button[type='submit']" hx-history="false"><input type="hidden" name="csrf" value="{token}"><label for="site-domain">Domain</label><input class="text-[18px]" id="site-domain" name="domain" value="{domain}" placeholder="example.com" maxlength="253" autocomplete="off" autocapitalize="none" spellcheck="false" aria-describedby="domain-help" required><p class="field-hint" id="domain-help">Domain only, without https:// or a path.</p><label for="site-title">Site title</label><input class="text-[18px]" id="site-title" name="site_title" value="{title}" maxlength="120" required><label for="site-favicon">Favicon <span class="font-normal text-slate-500">(optional)</span></label><input class="site-file" id="site-favicon" type="file" name="favicon" accept="image/png,image/x-icon,image/vnd.microsoft.icon,.png,.ico" aria-describedby="favicon-help"><p class="field-hint" id="favicon-help">PNG or ICO, up to 64 KB and 256 × 256 pixels. Files are validated and converted to PNG.{favicon_hint}</p><label for="site-timezone">Timezone</label><select class="site-select" id="site-timezone" name="timezone" required>{timezones}</select><label for="site-date-format">Date format</label><select class="site-select" id="site-date-format" name="date_format" required>{date_formats}</select><label for="site-time-format">Time format</label><select class="site-select" id="site-time-format" name="time_format" required>{time_formats}</select><p class="field-hint">Entry timestamps use these formats and this workspace’s timezone. Month names and AM/PM are displayed in English.</p><label for="site-language">Site language</label><select class="site-select" id="site-language" name="site_language" required>{languages}</select><label for="site-homepage">Homepage <span class="font-normal text-slate-500">(optional)</span></label><select class="site-select" id="site-homepage" name="homepage"><option value="">No homepage</option>{homepage}</select><p class="field-hint" id="homepage-help">The published entry shown at your domain’s root, such as example.com/. Publish an entry first to list it here.</p><div class="content-checkbox mt-6"><input type="checkbox" id="site-noindex" name="noindex" value="1" aria-describedby="noindex-help"{noindex}><label class="m-0" for="site-noindex">Hide this site from search engines</label></div><p class="field-hint" id="noindex-help">Adds a noindex tag to public pages so search engines won’t list them.</p><button class="primary text-[18px]" type="submit">{submit}</button><p class="alternate"><a href="/ord-manage/workspaces">Back to workspaces</a></p></form></section>"##
    )
}

async fn form_error(
    state: &AppState,
    headers: &HeaderMap,
    user: &User,
    input: &SiteInput,
    status: StatusCode,
    message: &str,
) -> Response {
    let token = web::csrf_token(headers, state.secure_cookies);
    let homepages = match input.workspace_id {
        Some(id) => homepage_options(&state.pool, id).await,
        None => Vec::new(),
    };
    let body = form(input, &token, Some(message), &homepages);
    if web::is_htmx(headers) {
        (
            status,
            [(
                header::SET_COOKIE,
                web::csrf_cookie(&token, state.secure_cookies),
            )],
            Html(body),
        )
            .into_response()
    } else {
        render(
            state,
            headers,
            user,
            if input.workspace_id.is_some() {
                "Edit workspace"
            } else {
                "Add workspace"
            },
            &body,
            status,
        )
        .await
    }
}

async fn new_workspace(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let user = match authenticated(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let token = web::csrf_token(&headers, state.secure_cookies);
    render(
        &state,
        &headers,
        &user,
        "Add workspace",
        &form(&SiteInput::defaults(), &token, None, &[]),
        StatusCode::OK,
    )
    .await
}

async fn edit_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    let user = match authenticated(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let row = match sqlx::query(&crate::db::sql("SELECT domain, site_title, timezone, date_format, time_format, site_language, noindex, homepage_entry_id FROM workspaces WHERE id = ? AND owner_id = ?"))
        .bind(id).bind(user.id).fetch_optional(&state.pool).await {
        Ok(Some(row)) => row,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let input = SiteInput {
        workspace_id: Some(id),
        domain: row.get("domain"),
        site_title: row.get("site_title"),
        homepage_entry_id: row.get("homepage_entry_id"),
        timezone: row.get("timezone"),
        date_format: row.get("date_format"),
        time_format: row.get("time_format"),
        site_language: row.get("site_language"),
        noindex: row.get::<i32, _>("noindex") != 0,
    };
    let homepages = homepage_options(&state.pool, id).await;
    let token = web::csrf_token(&headers, state.secure_cookies);
    render(
        &state,
        &headers,
        &user,
        "Edit workspace",
        &form(&input, &token, None, &homepages),
        StatusCode::OK,
    )
    .await
}

pub(super) async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    multipart: Multipart,
) -> Response {
    let user = match authenticated(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    match sqlx::query(&crate::db::sql(
        "SELECT id, date_format, time_format, noindex FROM workspaces WHERE id = ? AND owner_id = ?",
    ))
    .bind(id)
    .bind(user.id)
    .fetch_optional(&state.pool)
    .await
    {
        Ok(Some(row)) => {
            save(
                state,
                headers,
                user,
                multipart,
                SiteInput {
                    workspace_id: Some(id),
                    date_format: row.get("date_format"),
                    time_format: row.get("time_format"),
                    noindex: row.get::<i32, _>("noindex") != 0,
                    ..SiteInput::defaults()
                },
            )
            .await
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

pub(super) async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    multipart: Multipart,
) -> Response {
    let user = match authenticated(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    save(state, headers, user, multipart, SiteInput::defaults()).await
}

async fn save(
    state: AppState,
    headers: HeaderMap,
    user: User,
    mut multipart: Multipart,
    mut input: SiteInput,
) -> Response {
    let workspace_id = input.workspace_id;
    let mut values = HashMap::new();
    let mut seen = HashSet::new();
    let mut icon = None;
    let mut upload_error = None;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(_) => {
                return form_error(
                    &state,
                    &headers,
                    &user,
                    &input,
                    StatusCode::BAD_REQUEST,
                    "Invalid upload. The whole form must be smaller than 128 KB.",
                )
                .await;
            }
        };
        let name = field.name().unwrap_or_default().to_owned();
        if ![
            "csrf",
            "domain",
            "site_title",
            "timezone",
            "site_language",
            "date_format",
            "time_format",
            "favicon",
            "noindex",
            "homepage",
        ]
        .contains(&name.as_str())
            || !seen.insert(name.clone())
        {
            return form_error(
                &state,
                &headers,
                &user,
                &input,
                StatusCode::BAD_REQUEST,
                "The form contains unknown or duplicate fields.",
            )
            .await;
        }
        let bytes = match field.bytes().await {
            Ok(bytes) => bytes,
            Err(_) => {
                return form_error(
                    &state,
                    &headers,
                    &user,
                    &input,
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "The upload is too large. Favicon must be 64 KB or smaller.",
                )
                .await;
            }
        };
        if name == "favicon" {
            if bytes.len() > MAX_FAVICON {
                upload_error = Some("Favicon must be 64 KB or smaller.");
            } else if !bytes.is_empty() {
                icon = Some(bytes.to_vec());
            }
        } else {
            if bytes.len() > 512 {
                return form_error(
                    &state,
                    &headers,
                    &user,
                    &input,
                    StatusCode::BAD_REQUEST,
                    "A site setting is too long.",
                )
                .await;
            }
            let text = match String::from_utf8(bytes.to_vec()) {
                Ok(text) => text,
                Err(_) => {
                    return form_error(
                        &state,
                        &headers,
                        &user,
                        &input,
                        StatusCode::BAD_REQUEST,
                        "Site settings must be valid text.",
                    )
                    .await;
                }
            };
            values.insert(name, text);
        }
    }
    let csrf = values.remove("csrf").unwrap_or_default();
    input.domain = values.remove("domain").unwrap_or_default();
    input.site_title = values.remove("site_title").unwrap_or_default();
    input.timezone = values.remove("timezone").unwrap_or_default();
    input.site_language = values.remove("site_language").unwrap_or_default();
    input.date_format = values.remove("date_format").unwrap_or(input.date_format);
    input.time_format = values.remove("time_format").unwrap_or(input.time_format);
    input.noindex = values.remove("noindex").is_some();
    let homepage = values.remove("homepage").unwrap_or_default();
    input.homepage_entry_id = match homepage.trim() {
        "" => None,
        raw => match raw.parse::<u64>() {
            Ok(id) => Some(id),
            Err(_) => {
                return form_error(
                    &state,
                    &headers,
                    &user,
                    &input,
                    StatusCode::BAD_REQUEST,
                    "Choose a valid homepage entry.",
                )
                .await;
            }
        },
    };
    if !web::valid_csrf(&headers, &csrf, state.secure_cookies) {
        return form_error(
            &state,
            &headers,
            &user,
            &input,
            StatusCode::FORBIDDEN,
            "This form expired. Refresh and try again.",
        )
        .await;
    }
    if let Err(message) = input.validate() {
        return form_error(
            &state,
            &headers,
            &user,
            &input,
            StatusCode::BAD_REQUEST,
            message,
        )
        .await;
    }
    if let Some(entry_id) = input.homepage_entry_id {
        let exists: i64 = sqlx::query_scalar(&crate::db::sql("SELECT COUNT(*) FROM content_entries e JOIN content_types t ON t.id = e.content_type_id WHERE e.id = ? AND t.workspace_id = ? AND e.status = 'published'"))
            .bind(entry_id)
            .bind(workspace_id.unwrap_or(0))
            .fetch_one(&state.pool)
            .await
            .unwrap_or(0);
        if exists == 0 {
            return form_error(
                &state,
                &headers,
                &user,
                &input,
                StatusCode::BAD_REQUEST,
                "Choose a published entry from this site as the homepage.",
            )
            .await;
        }
    }
    if let Some(message) = upload_error {
        return form_error(
            &state,
            &headers,
            &user,
            &input,
            StatusCode::PAYLOAD_TOO_LARGE,
            message,
        )
        .await;
    }
    let icon = if let Some(bytes) = icon {
        match tokio::task::spawn_blocking(move || normalize_favicon(bytes)).await {
            Ok(Ok(icon)) => Some(icon),
            Ok(Err(message)) => {
                return form_error(
                    &state,
                    &headers,
                    &user,
                    &input,
                    StatusCode::BAD_REQUEST,
                    message,
                )
                .await;
            }
            Err(_) => {
                return form_error(
                    &state,
                    &headers,
                    &user,
                    &input,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Could not process the favicon. Please try again.",
                )
                .await;
            }
        }
    } else {
        None
    };
    let result = if let Some(id) = workspace_id {
        sqlx::query(&crate::db::sql("UPDATE workspaces SET domain = ?, site_title = ?, timezone = ?, site_language = ?, date_format = ?, time_format = ?, noindex = ?, favicon = COALESCE(?, favicon), homepage_entry_id = ? WHERE id = ? AND owner_id = ?"))
            .bind(&input.domain).bind(&input.site_title).bind(&input.timezone).bind(&input.site_language).bind(&input.date_format).bind(&input.time_format).bind(input.noindex).bind(icon).bind(input.homepage_entry_id).bind(id).bind(user.id).execute(&state.pool).await
    } else {
        sqlx::query(&crate::db::sql("INSERT INTO workspaces (owner_id, domain, site_title, timezone, site_language, date_format, time_format, noindex, favicon, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, UTC_TIMESTAMP())"))
            .bind(user.id).bind(&input.domain).bind(&input.site_title).bind(&input.timezone).bind(&input.site_language).bind(&input.date_format).bind(&input.time_format).bind(input.noindex).bind(icon).execute(&state.pool).await
    };
    match result {
        Ok(result) => web::redirect(
            &headers,
            &format!(
                "/ord-manage/workspaces/{}",
                workspace_id.unwrap_or(result.last_insert_id())
            ),
        ),
        Err(error)
            if error
                .as_database_error()
                .is_some_and(|error| error.is_unique_violation()) =>
        {
            form_error(
                &state,
                &headers,
                &user,
                &input,
                StatusCode::CONFLICT,
                "You already have a workspace for this domain.",
            )
            .await
        }
        Err(_) => {
            form_error(
                &state,
                &headers,
                &user,
                &input,
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not save the workspace. Please try again.",
            )
            .await
        }
    }
}

async fn list(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let user = match authenticated(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let active_id = current_workspace(&state, user.id).await.map(|site| site.id);
    let rows = match sqlx::query(&crate::db::sql("SELECT id, domain, site_title, favicon IS NOT NULL AS has_icon FROM workspaces WHERE owner_id = ? ORDER BY created_at DESC, id DESC")).bind(user.id).fetch_all(&state.pool).await {
        Ok(rows) => rows, Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let mut cards = String::new();
    for row in rows {
        let id: u64 = row.get("id");
        let site_title: &str = row.get("site_title");
        let title = web::escape(site_title);
        let domain = web::escape(row.get::<&str, _>("domain"));
        let icon = if row.get::<i32, _>("has_icon") != 0 {
            format!(
                r#"<img src="/ord-manage/workspaces/{id}/favicon" width="36" height="36" alt="">"#
            )
        } else {
            let initial = web::escape(
                &site_title
                    .chars()
                    .next()
                    .unwrap_or('S')
                    .to_uppercase()
                    .to_string(),
            );
            format!("<span class=\"workspace-avatar\">{initial}</span>")
        };
        let active = Some(id) == active_id;
        let marker = if active {
            "<span class=\"workspace-active-label\">Active</span>"
        } else {
            ""
        };
        let current = if active { " aria-current=\"page\"" } else { "" };
        cards.push_str(&format!(r#"<article class="card site-card workspace-site-card"><a class="workspace-site-main" href="/ord-manage/workspaces/{id}"{current}>{icon}<div class="min-w-0"><div class="workspace-site-title"><h2>{title}</h2>{marker}</div><p>{domain}</p></div></a><div class="workspace-site-actions"><a class="workspace-edit" href="/ord-manage/workspaces/{id}/edit" aria-label="Edit {title}" title="Edit workspace"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="m16 3 5 5M4 20l4-1L21 6a2.1 2.1 0 0 0-3-3L5 16l-1 4Z"/></svg></a><a class="workspace-open" href="/ord-manage/workspaces/{id}">Open<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M5 12h14m-6-6 6 6-6 6"/></svg></a></div></article>"#));
    }
    if cards.is_empty() {
        cards = "<section class=\"card\"><h2>No workspaces yet</h2><p>Add your first site to get started.</p></section>".into();
    }
    let body = format!(
        r#"<section class="dashboard"><div class="dashboard-heading"><div><p class="eyebrow">YOUR SITES</p><h1>Workspaces</h1><p class="intro">Choose a site or create a new workspace.</p></div><a class="site-action" href="/ord-manage/workspaces/new">+ Add workspace</a></div><div class="grid gap-4">{cards}</div></section>"#
    );
    render(&state, &headers, &user, "Workspaces", &body, StatusCode::OK).await
}

async fn show(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let user = match authenticated(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let row = match sqlx::query(&crate::db::sql("SELECT domain, site_title, timezone, date_format, time_format, site_language, noindex, favicon IS NOT NULL AS has_icon FROM workspaces WHERE id = ? AND owner_id = ?")).bind(id).bind(user.id).fetch_optional(&state.pool).await {
        Ok(Some(row)) => row, Ok(None) => return StatusCode::NOT_FOUND.into_response(), Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if !set_current_workspace(&state, user.id, Some(id)).await {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if let Some(next) = query.get("next")
        && next.starts_with('/')
        && !next.starts_with("//")
        && next
            .bytes()
            .all(|c| c.is_ascii() && !c.is_ascii_control() && c != b'\\')
    {
        return Redirect::to(next).into_response();
    }
    let title = web::escape(row.get::<&str, _>("site_title"));
    let domain = web::escape(row.get::<&str, _>("domain"));
    let timezone = web::escape(row.get::<&str, _>("timezone"));
    let date_format = web::escape(
        DATE_FORMATS
            .iter()
            .find(|(key, _, _)| *key == row.get::<&str, _>("date_format"))
            .map_or("Unknown", |(_, label, _)| *label),
    );
    let time_format = web::escape(
        TIME_FORMATS
            .iter()
            .find(|(key, _, _)| *key == row.get::<&str, _>("time_format"))
            .map_or("Unknown", |(_, label, _)| *label),
    );
    let language = row.get::<&str, _>("site_language");
    let language = web::escape(
        LANGUAGES
            .iter()
            .find(|(code, _)| *code == language)
            .map_or(language, |(_, name)| *name),
    );
    let icon = if row.get::<i32, _>("has_icon") != 0 {
        format!(
            r#"<img src="/ord-manage/workspaces/{id}/favicon" width="40" height="40" alt="Site favicon" class="mb-5">"#
        )
    } else {
        String::new()
    };
    let indexing = if row.get::<i32, _>("noindex") != 0 {
        "Hidden (noindex)"
    } else {
        "Allowed"
    };
    let body = format!(
        r#"<section class="card w-full">{icon}<p class="eyebrow">WORKSPACE</p><h1>{title}</h1><p class="message success" role="status">This is now your active workspace. Hosting and DNS are configured separately.</p><div class="content-actions"><a class="site-action" href="/ord-manage/workspaces/{id}/edit">Edit workspace</a></div><dl><dt>Domain</dt><dd>{domain}</dd><dt>Site title</dt><dd>{title}</dd><dt>Timezone</dt><dd>{timezone}</dd><dt>Date format</dt><dd>{date_format}</dd><dt>Time format</dt><dd>{time_format}</dd><dt>Site language</dt><dd>{language}</dd><dt>Search indexing</dt><dd>{indexing}</dd></dl><p class="alternate"><a href="/ord-manage/workspaces">Switch workspace</a> · <a href="/ord-manage/workspaces/new">Add another site</a></p></section>"#
    );
    render(
        &state,
        &headers,
        &user,
        "Workspace settings",
        &body,
        StatusCode::OK,
    )
    .await
}

async fn favicon(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Response {
    let user = match authenticated(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    match sqlx::query_scalar::<_, Option<Vec<u8>>>(&crate::db::sql(
        "SELECT favicon FROM workspaces WHERE id = ? AND owner_id = ?",
    ))
    .bind(id)
    .bind(user.id)
    .fetch_optional(&state.pool)
    .await
    {
        Ok(Some(Some(bytes))) => ([(header::CONTENT_TYPE, "image/png")], bytes).into_response(),
        Ok(_) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use sqlx::mysql::MySqlPoolOptions;
    use tower::ServiceExt;

    fn input() -> SiteInput {
        SiteInput {
            workspace_id: None,
            domain: " EXAMPLE.com. ".into(),
            site_title: " My site ".into(),
            homepage_entry_id: None,
            timezone: "Europe/Amsterdam".into(),
            date_format: "ymd".into(),
            time_format: "24h".into(),
            site_language: "nl".into(),
            noindex: false,
        }
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut output = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(width, height)
            .write_to(&mut output, ImageFormat::Png)
            .unwrap();
        output.into_inner()
    }

    #[test]
    fn validates_date_and_time_format_preferences() {
        assert_eq!(SiteInput::defaults().date_format, "ymd");
        assert_eq!(SiteInput::defaults().time_format, "24h");
        for (date, _, _) in DATE_FORMATS {
            for (time, _, _) in TIME_FORMATS {
                let mut site = input();
                site.date_format = (*date).into();
                site.time_format = (*time).into();
                assert!(site.validate().is_ok());
                let html = form(&site, "test-token", None, &[]);
                assert!(html.contains(&format!("value=\"{date}\" selected")));
                assert!(html.contains(&format!("value=\"{time}\" selected")));
            }
        }
        for invalid in ["", "%Q", "custom", "<script>"] {
            let mut site = input();
            site.date_format = invalid.into();
            assert!(site.validate().is_err());
            site = input();
            site.time_format = invalid.into();
            assert!(site.validate().is_err());
        }
    }

    #[test]
    fn validates_site_settings_and_escapes_forms() {
        let mut site = input();
        assert!(site.validate().is_ok());
        assert_eq!(site.domain, "example.com");
        assert_eq!(site.site_title, "My site");
        for domain in [
            "https://example.com",
            "example.com/path",
            "example.com:8080",
            "-bad.example",
            "bad..example",
            "192.168.1.1",
            "example",
            "x.<script>",
        ] {
            let mut site = input();
            site.domain = domain.into();
            assert!(site.validate().is_err());
        }
        let mut site = input();
        site.site_title = " ".into();
        assert!(site.validate().is_err());
        site.site_title = "x".repeat(121);
        assert!(site.validate().is_err());
        site = input();
        site.timezone = "Mars/Space".into();
        assert!(site.validate().is_err());
        site = input();
        site.site_language = "unsupported".into();
        assert!(site.validate().is_err());
        site = input();
        site.site_title = "\"><script>alert(1)</script>".into();
        let html = form(&site, "safe-token", None, &[]);
        assert!(!html.contains("max-w-"));
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains("hx-encoding=\"multipart/form-data\""));
        assert!(html.contains("Europe/Amsterdam"));
        assert!(html.contains("name=\"date_format\""));
        assert!(html.contains("name=\"time_format\""));
        assert!(html.contains("name=\"noindex\""));
        assert!(!html.contains("id=\"site-noindex\" name=\"noindex\" value=\"1\" aria-describedby=\"noindex-help\" checked"));
        site.noindex = true;
        assert!(form(&site, "safe-token", None, &[]).contains("id=\"site-noindex\" name=\"noindex\" value=\"1\" aria-describedby=\"noindex-help\" checked"));
    }

    #[test]
    fn validates_and_normalizes_uploaded_icons() {
        let bytes = normalize_favicon(png(32, 32)).unwrap();
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(normalize_favicon(b"<svg onload='alert(1)'/>".to_vec()).is_err());
        assert!(normalize_favicon(b"\x89PNG\r\n\x1a\ninvalid".to_vec()).is_err());
        assert!(normalize_favicon(vec![0; MAX_FAVICON + 1]).is_err());
        assert!(normalize_favicon(png(257, 257)).is_err());
        let mut ico = Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(16, 16)
            .write_to(&mut ico, ImageFormat::Ico)
            .unwrap();
        assert!(
            normalize_favicon(ico.into_inner())
                .unwrap()
                .starts_with(b"\x89PNG")
        );
    }

    async fn request(
        app: &Router,
        method: &str,
        path: &str,
        body: Vec<u8>,
        cookies: &str,
        content_type: &str,
        htmx: bool,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, cookies)
            .header(header::CONTENT_TYPE, content_type);
        if htmx {
            builder = builder.header("hx-request", "true");
        }
        let response = app
            .clone()
            .oneshot(builder.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = to_bytes(response.into_body(), 262144)
            .await
            .unwrap()
            .to_vec();
        (status, headers, body)
    }

    fn cookie(headers: &HeaderMap, name: &str) -> String {
        headers
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find(|v| v.starts_with(&format!("{name}=")))
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .into()
    }

    fn multipart(fields: &[(&str, &str)], file: Option<&[u8]>) -> Vec<u8> {
        let mut bytes = Vec::new();
        for (key, value) in fields {
            bytes.extend_from_slice(format!("--ORDSiteBoundary\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{value}\r\n").as_bytes());
        }
        if let Some(file) = file {
            bytes.extend_from_slice(b"--ORDSiteBoundary\r\nContent-Disposition: form-data; name=\"favicon\"; filename=\"icon.png\"\r\nContent-Type: image/png\r\n\r\n");
            bytes.extend_from_slice(file);
            bytes.extend_from_slice(b"\r\n");
        }
        bytes.extend_from_slice(b"--ORDSiteBoundary--\r\n");
        bytes
    }

    #[tokio::test]
    #[ignore = "requires a dedicated MySQL database in TEST_DATABASE_URL"]
    async fn mysql_workspace_creation_and_ownership() {
        let pool = MySqlPoolOptions::new()
            .connect(&std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required"))
            .await
            .unwrap();
        super::super::initialize(&pool).await.unwrap();
        let app = super::super::router(pool.clone(), true).await.unwrap();
        assert_eq!(
            request(&app, "GET", "/ord-manage/workspaces", vec![], "", "", false)
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        let mut users = Vec::new();
        for _ in 0..2 {
            let name = format!("site_{}", &super::super::new_token()[..16]);
            let registration = serde_json::json!({"email": format!("{name}@example.com"), "username": name, "password": "long-test-password"}).to_string();
            assert_eq!(
                request(
                    &app,
                    "POST",
                    "/ord-manage/auth/register",
                    registration.into_bytes(),
                    "",
                    "application/json",
                    false
                )
                .await
                .0,
                StatusCode::CREATED
            );
            let login = serde_json::json!({"identifier": name, "password": "long-test-password"})
                .to_string();
            let (status, headers, _) = request(
                &app,
                "POST",
                "/ord-manage/auth/login",
                login.into_bytes(),
                "",
                "application/json",
                false,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let session = cookie(&headers, "ord_session");
            let (status, headers, body) = request(
                &app,
                "GET",
                "/ord-manage/workspaces/new",
                vec![],
                &session,
                "",
                false,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert!(String::from_utf8_lossy(&body).contains("Site language"));
            let csrf = cookie(&headers, "__Host-ord_csrf");
            let token = csrf.split_once('=').unwrap().1.to_owned();
            users.push((name, format!("{session}; {csrf}"), token));
        }
        let (name, cookies, token) = &users[0];
        let domain = format!("{}.example.com", name.replace('_', "-"));
        let fields = [
            ("csrf", token.as_str()),
            ("domain", domain.as_str()),
            ("site_title", "A test site"),
            ("timezone", "Europe/Amsterdam"),
            ("site_language", "nl"),
            ("date_format", "dmy_dash"),
            ("time_format", "24h_seconds"),
        ];
        let content_type = "multipart/form-data; boundary=ORDSiteBoundary";
        let mut invalid = fields;
        invalid[0].1 = "wrong-token";
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/workspaces/new",
                multipart(&invalid, None),
                cookies,
                content_type,
                true
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        for (index, value) in [
            (1, "https://bad.example"),
            (2, ""),
            (3, "Mars/Space"),
            (4, "bad-language"),
        ] {
            let mut invalid = fields;
            invalid[index].1 = value;
            assert_eq!(
                request(
                    &app,
                    "POST",
                    "/ord-manage/workspaces/new",
                    multipart(&invalid, None),
                    cookies,
                    content_type,
                    true
                )
                .await
                .0,
                StatusCode::BAD_REQUEST
            );
        }
        let mut unknown = fields.to_vec();
        unknown.push(("owner_id", "1"));
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/workspaces/new",
                multipart(&unknown, None),
                cookies,
                content_type,
                true
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/workspaces/new",
                multipart(&fields, Some(b"<svg/>")),
                cookies,
                content_type,
                true
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        let (status, _, body) = request(
            &app,
            "POST",
            "/ord-manage/workspaces/new",
            multipart(&fields, Some(&vec![0; MAX_FAVICON + 1])),
            cookies,
            content_type,
            true,
        )
        .await;
        let html = String::from_utf8_lossy(&body);
        let message = html
            .split("role=\"alert\">")
            .nth(1)
            .and_then(|message| message.split("</p>").next())
            .unwrap_or("No HTML error");
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{message}");
        let mut pixels = vec![0; 64 * 64 * 4];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut pixels);
        let mut output = Cursor::new(Vec::new());
        image::RgbaImage::from_raw(64, 64, pixels)
            .unwrap()
            .write_to(&mut output, ImageFormat::Png)
            .unwrap();
        let valid_png = output.into_inner();
        assert!(valid_png.len() > 4096);
        let (status, headers, body) = request(
            &app,
            "POST",
            "/ord-manage/workspaces/new",
            multipart(&fields, Some(&valid_png)),
            cookies,
            content_type,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let location = headers["hx-redirect"].to_str().unwrap();
        let (status, _, body) = request(&app, "GET", location, vec![], cookies, "", false).await;
        assert_eq!(status, StatusCode::OK);
        let html = String::from_utf8_lossy(&body);
        assert!(html.contains("A test site"));
        assert!(html.contains("Europe/Amsterdam"));
        assert!(html.contains("Nederlands"));
        let (status, headers, bytes) = request(
            &app,
            "GET",
            &format!("{location}/favicon"),
            vec![],
            cookies,
            "",
            false,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "image/png");
        assert!(bytes.starts_with(b"\x89PNG"));
        for path in [location.to_owned(), format!("{location}/favicon")] {
            assert_eq!(
                request(&app, "GET", &path, vec![], &users[1].1, "", false)
                    .await
                    .0,
                StatusCode::NOT_FOUND
            );
        }
        let (_, _, body) = request(
            &app,
            "GET",
            "/ord-manage/workspaces",
            vec![],
            &users[1].1,
            "",
            false,
        )
        .await;
        assert!(!String::from_utf8_lossy(&body).contains("A test site"));
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/workspaces/new",
                multipart(&fields, None),
                cookies,
                content_type,
                true
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        let mut upper = fields;
        let uppercase_domain = domain.to_uppercase();
        upper[1].1 = &uppercase_domain;
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/workspaces/new",
                multipart(&upper, None),
                cookies,
                content_type,
                false
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        let (status, _, body) = request(
            &app,
            "GET",
            "/ord-manage/workspaces",
            vec![],
            cookies,
            "",
            false,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(String::from_utf8_lossy(&body).contains("A test site"));
        let mut other_domain = fields;
        let second_domain = format!("second-{domain}");
        other_domain[1].1 = &second_domain;
        let (status, headers, _) = request(
            &app,
            "POST",
            "/ord-manage/workspaces/new",
            multipart(&other_domain, None),
            cookies,
            content_type,
            false,
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let location = headers[header::LOCATION].to_str().unwrap();
        assert_eq!(
            request(
                &app,
                "GET",
                &format!("{location}/favicon"),
                vec![],
                cookies,
                "",
                false
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        // Opening a workspace makes it the active workspace.
        let second_id: u64 = location.rsplit('/').next().unwrap().parse().unwrap();
        let (status, _, body) = request(&app, "GET", location, vec![], cookies, "", false).await;
        assert_eq!(status, StatusCode::OK);
        assert!(String::from_utf8_lossy(&body).contains("active workspace"));
        let current: Option<u64> = sqlx::query_scalar(&crate::db::sql(
            "SELECT current_workspace_id FROM users WHERE username = ?",
        ))
        .bind(name)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(current, Some(second_id));
        let first_id: u64 = sqlx::query_scalar(&crate::db::sql(
            "SELECT w.id FROM workspaces w JOIN users u ON u.id = w.owner_id WHERE u.username = ? AND w.domain = ?",
        ))
        .bind(name)
        .bind(&domain)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_ne!(first_id, second_id);
        // Dashboard and the workspace list reflect the active workspace.
        let (_, _, body) = request(&app, "GET", "/ord-manage/", vec![], cookies, "", false).await;
        let html = String::from_utf8_lossy(&body);
        assert!(html.contains("ACTIVE WORKSPACE"));
        assert!(html.contains("A test site"));
        let (_, _, body) = request(
            &app,
            "GET",
            "/ord-manage/workspaces",
            vec![],
            cookies,
            "",
            false,
        )
        .await;
        assert!(String::from_utf8_lossy(&body).contains("workspace-active-label"));
        // Switching back to the first workspace updates the selection.
        let first_location = format!("/ord-manage/workspaces/{first_id}");
        let (status, _, _) =
            request(&app, "GET", &first_location, vec![], cookies, "", false).await;
        assert_eq!(status, StatusCode::OK);
        let current: Option<u64> = sqlx::query_scalar(&crate::db::sql(
            "SELECT current_workspace_id FROM users WHERE username = ?",
        ))
        .bind(name)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(current, Some(first_id));
        let edit_app = super::super::router(pool.clone(), true).await.unwrap();
        let edit_path = format!("{first_location}/edit");
        let (status, _, body) =
            request(&edit_app, "GET", &edit_path, vec![], cookies, "", false).await;
        assert_eq!(status, StatusCode::OK);
        let html = String::from_utf8_lossy(&body);
        assert!(html.contains("Edit workspace"));
        assert!(html.contains(&domain));
        assert!(html.contains("Leave blank to keep the current favicon"));
        assert_eq!(
            request(&edit_app, "GET", &edit_path, vec![], "", "", false)
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            request(&edit_app, "GET", &edit_path, vec![], &users[1].1, "", false)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(
                &edit_app,
                "POST",
                &edit_path,
                multipart(&fields, None),
                &users[1].1,
                content_type,
                false
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        let mut bad_csrf = fields;
        bad_csrf[0].1 = "invalid";
        assert_eq!(
            request(
                &edit_app,
                "POST",
                &edit_path,
                multipart(&bad_csrf, None),
                cookies,
                content_type,
                true
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let mut invalid = fields;
        invalid[1].1 = "https://bad.example";
        let (status, _, body) = request(
            &edit_app,
            "POST",
            &edit_path,
            multipart(&invalid, None),
            cookies,
            content_type,
            true,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(String::from_utf8_lossy(&body).contains(&format!("action=\"{edit_path}\"")));
        let old_icon: Vec<u8> = sqlx::query_scalar(&crate::db::sql(
            "SELECT favicon FROM workspaces WHERE id = ?",
        ))
        .bind(first_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let edited_domain = format!("edited-{domain}");
        let edited = [
            ("csrf", token.as_str()),
            ("domain", edited_domain.as_str()),
            ("site_title", "Updated workspace"),
            ("timezone", "Asia/Tokyo"),
            ("site_language", "en"),
            ("date_format", "dmy_slash"),
            ("time_format", "12h"),
        ];
        let (status, headers, _) = request(
            &edit_app,
            "POST",
            &edit_path,
            multipart(&edited, None),
            cookies,
            content_type,
            false,
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers[header::LOCATION], first_location);
        let row = sqlx::query(&crate::db::sql("SELECT domain, site_title, timezone, site_language, date_format, time_format, favicon FROM workspaces WHERE id = ?")).bind(first_id).fetch_one(&pool).await.unwrap();
        assert_eq!(row.get::<String, _>("domain"), edited_domain);
        assert_eq!(row.get::<String, _>("site_title"), "Updated workspace");
        assert_eq!(row.get::<String, _>("timezone"), "Asia/Tokyo");
        assert_eq!(row.get::<String, _>("site_language"), "en");
        assert_eq!(row.get::<String, _>("date_format"), "dmy_slash");
        assert_eq!(row.get::<String, _>("time_format"), "12h");
        assert_eq!(row.get::<Vec<u8>, _>("favicon"), old_icon);
        let (_, _, body) = request(&edit_app, "GET", &edit_path, vec![], cookies, "", false).await;
        let html = String::from_utf8_lossy(&body);
        assert!(html.contains("value=\"dmy_slash\" selected"));
        assert!(html.contains("value=\"12h\" selected"));
        let mut invalid_format = edited;
        invalid_format[5].1 = "%Q";
        assert_eq!(
            request(
                &edit_app,
                "POST",
                &edit_path,
                multipart(&invalid_format, None),
                cookies,
                content_type,
                true
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(
                &edit_app,
                "POST",
                &edit_path,
                multipart(&edited[..5], None),
                cookies,
                content_type,
                false
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        super::initialize(&pool).await.unwrap();
        let stored = sqlx::query(&crate::db::sql(
            "SELECT date_format, time_format FROM workspaces WHERE id = ?",
        ))
        .bind(first_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored.get::<String, _>("date_format"), "dmy_slash");
        assert_eq!(stored.get::<String, _>("time_format"), "12h");
        let mut duplicate = edited;
        duplicate[1].1 = &second_domain;
        assert_eq!(
            request(
                &edit_app,
                "POST",
                &edit_path,
                multipart(&duplicate, None),
                cookies,
                content_type,
                true
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            request(
                &edit_app,
                "POST",
                &edit_path,
                multipart(&edited, Some(&valid_png)),
                cookies,
                content_type,
                true
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            request(
                &edit_app,
                "POST",
                &edit_path,
                multipart(&edited, Some(&png(16, 16))),
                cookies,
                content_type,
                true
            )
            .await
            .0,
            StatusCode::OK
        );
        let icon: Vec<u8> = sqlx::query_scalar(&crate::db::sql(
            "SELECT favicon FROM workspaces WHERE id = ?",
        ))
        .bind(first_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_ne!(icon, old_icon);
        assert!(icon.starts_with(b"\x89PNG"));
        let (_, _, body) =
            request(&edit_app, "GET", "/ord-manage/", vec![], cookies, "", false).await;
        assert!(String::from_utf8_lossy(&body).contains("Updated workspace"));
        for (name, _, _) in users {
            sqlx::query(&crate::db::sql("DELETE FROM users WHERE username = ?"))
                .bind(name)
                .execute(&pool)
                .await
                .unwrap();
        }
    }
}
