use super::{AppState, web, workspaces};
use axum::{
    Extension, Router,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, Uri, header, uri::Authority},
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use sqlx::{MySql, MySqlConnection, MySqlPool, QueryBuilder, Row};
use std::{collections::HashMap, net::SocketAddr};

pub(super) mod sitemap;

pub(super) async fn initialize(pool: &MySqlPool) -> Result<(), sqlx::Error> {
    for (table, column, statement) in [
        (
            "content_types",
            "permalink_pattern",
            "ALTER TABLE content_types ADD COLUMN permalink_pattern VARCHAR(180) CHARACTER SET ascii NULL",
        ),
        (
            "content_entries",
            "slug",
            "ALTER TABLE content_entries ADD COLUMN slug VARCHAR(120) CHARACTER SET ascii NULL",
        ),
        (
            "content_types",
            "permalink_slash",
            "ALTER TABLE content_types ADD COLUMN permalink_slash TINYINT(1) NOT NULL DEFAULT 0",
        ),
        (
            "workspaces",
            "homepage_entry_id",
            "ALTER TABLE workspaces ADD COLUMN homepage_entry_id BIGINT UNSIGNED NULL, ADD CONSTRAINT workspace_homepage_entry FOREIGN KEY (homepage_entry_id) REFERENCES content_entries(id) ON DELETE SET NULL",
        ),
    ] {
        let exists: i64 = sqlx::query_scalar(&crate::db::sql("SELECT COUNT(*) FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? AND COLUMN_NAME = ?"))
            .bind(crate::db::table(table))
            .bind(column)
            .fetch_one(pool)
            .await?;
        if exists == 0
            && let Err(error) = sqlx::query(&crate::db::sql(statement)).execute(pool).await
            && !mysql_error(&error, 1060)
        {
            return Err(error);
        }
    }
    sqlx::query(&crate::db::sql(
        "UPDATE content_entries SET slug = CONCAT('entry-', id) WHERE slug IS NULL",
    ))
    .execute(pool)
    .await?;
    for (table, index, statement) in [
        (
            "workspaces",
            "public_domain",
            "ALTER TABLE workspaces ADD INDEX public_domain (domain)",
        ),
        (
            "content_types",
            "workspace_permalink",
            "ALTER TABLE content_types ADD UNIQUE KEY workspace_permalink (workspace_id, permalink_pattern)",
        ),
        (
            "content_entries",
            "collection_entry_slug",
            "ALTER TABLE content_entries ADD UNIQUE KEY collection_entry_slug (content_type_id, slug)",
        ),
    ] {
        let exists: i64 = sqlx::query_scalar(&crate::db::sql("SELECT COUNT(*) FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? AND INDEX_NAME = ?"))
            .bind(crate::db::table(table))
            .bind(index)
            .fetch_one(pool)
            .await?;
        if exists == 0
            && let Err(error) = sqlx::query(&crate::db::sql(statement)).execute(pool).await
            && !mysql_error(&error, 1061)
        {
            return Err(error);
        }
    }
    Ok(())
}

fn mysql_error(error: &sqlx::Error, number: u16) -> bool {
    error
        .as_database_error()
        .and_then(|error| error.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>())
        .is_some_and(|error| error.number() == number)
}

pub(super) fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 120
        && slug.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

pub(super) fn valid_pattern(pattern: &str) -> bool {
    if pattern == "/{slug}" {
        return true;
    }
    let Some(prefix) = pattern
        .strip_prefix('/')
        .and_then(|path| path.strip_suffix("/{slug}"))
    else {
        return false;
    };
    let parts: Vec<_> = prefix.split('/').collect();
    pattern.len() <= 180
        && parts.len() <= 6
        && !matches!(
            parts[0],
            "login"
                | "register"
                | "logout"
                | "auth"
                | "account"
                | "assets"
                | "media"
                | "uploads"
                | "dashboard"
                | "content-types"
                | "customizer"
                | "ord-manage"
                | "workspaces"
                | "health"
                | "sites"
                | "themes"
                | "admin"
                | "api"
        )
        && parts
            .iter()
            .all(|part| part.len() <= 64 && valid_slug(part))
}

pub(super) fn slugify(title: &str) -> String {
    let mut slug = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 96 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        "entry".into()
    } else {
        slug.into()
    }
}

pub(super) async fn available_slug(
    connection: &mut MySqlConnection,
    collection_id: u64,
    title: &str,
) -> Result<String, sqlx::Error> {
    let base = slugify(title);
    for ordinal in 1..=100 {
        let slug = if ordinal == 1 {
            base.clone()
        } else {
            format!("{base}-{ordinal}")
        };
        let exists: i64 = sqlx::query_scalar(&crate::db::sql(
            "SELECT COUNT(*) FROM content_entries WHERE content_type_id = ? AND slug = ?",
        ))
        .bind(collection_id)
        .bind(&slug)
        .fetch_one(&mut *connection)
        .await?;
        if exists == 0 {
            return Ok(slug);
        }
    }
    Ok(format!(
        "{base}-{}",
        super::new_token().get(..16).unwrap_or_default()
    ))
}

pub(super) fn entry_path(pattern: &str, slug: &str) -> Option<String> {
    (valid_pattern(pattern) && valid_slug(slug)).then(|| pattern.replace("{slug}", slug))
}

/// The public entry URL including the collection's trailing-slash preference.
pub(super) fn entry_url(pattern: &str, slug: &str, slash: bool) -> Option<String> {
    entry_path(pattern, slug).map(|path| if slash { format!("{path}/") } else { path })
}

pub(super) fn preview_path(
    workspace_id: u64,
    pattern: &str,
    slug: &str,
    slash: bool,
) -> Option<String> {
    entry_url(pattern, slug, slash).map(|path| format!("/sites/{workspace_id}{path}"))
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/sites/{workspace_id}", get(preview_home))
        .route("/sites/{workspace_id}/{*path}", get(public_preview))
}

fn not_found() -> Response {
    (axum::http::StatusCode::NOT_FOUND, Html("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Page not found</title></head><body><h1>Page not found</h1></body></html>")).into_response()
}

/// Themed 404 using the workspace theme's `404.html`, when present.
async fn themed_not_found(
    pool: &MySqlPool,
    workspace_id: u64,
    path: &str,
    base_url: &str,
) -> Response {
    let site = match sqlx::query(&crate::db::sql(
        "SELECT site_title, site_language, domain, timezone, date_format FROM workspaces WHERE id = ?",
    ))
    .bind(workspace_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(site)) => site,
        Ok(None) => return not_found(),
        Err(_) => return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let Some(theme) = super::themes::resolved_theme(pool, workspace_id, None).await else {
        return not_found();
    };
    let title = super::plugins::not_found_title(
        pool,
        workspace_id,
        &serde_json::json!({
            "title": "Page not found",
            "url": path,
            "domain": site.get::<Option<String>, _>("domain").unwrap_or_default(),
            "site_title": site.get::<&str, _>("site_title"),
        }),
    )
    .await
    .unwrap_or_else(|| "Page not found".to_owned());
    let vars = HashMap::from([
        ("title".into(), web::escape(&title)),
        (
            "site_title".into(),
            web::escape(site.get::<&str, _>("site_title")),
        ),
        (
            "language".into(),
            web::escape(site.get::<&str, _>("site_language")),
        ),
        (
            "robots".into(),
            r#"<meta name="robots" content="noindex">"#.into(),
        ),
        ("slug".into(), String::new()),
        ("url".into(), web::escape(path)),
        ("home_url".into(), "/".into()),
        ("domain".into(), web::escape(site.get::<&str, _>("domain"))),
    ]);
    let menus = super::menus::rendered_menus(pool, workspace_id).await;
    let (site_values, site_html_fields) = super::customizer::site_values(pool, workspace_id).await;
    let plugin_vars = super::plugins::template_vars(
        pool,
        workspace_id,
        &serde_json::json!({"title": title, "url": path}),
    )
    .await;
    let mut entries: Vec<super::themes::Entry> = Vec::new();
    let day = local_day(site.get("timezone"), std::time::SystemTime::now());
    for collection in super::themes::not_found_collections(&theme) {
        let mut query = collection_query(
            &collection,
            workspace_id,
            None,
            "",
            None,
            CollectionSelect::Entries { day },
        );
        query
            .push(" LIMIT ")
            .push_bind(u32::from(collection.limit))
            .push(" OFFSET ")
            .push_bind(u64::from(collection.skip));
        let rows = match query.build().fetch_all(pool).await {
            Ok(rows) => rows,
            Err(_) => return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
        entries.extend(
            rows.iter()
                .filter_map(|entry| collection_entry(entry, &site, &collection)),
        );
    }
    let Some(mut page) = super::themes::render_not_found(
        &theme,
        &vars,
        &entries,
        &menus,
        &site_values,
        &site_html_fields,
        &plugin_vars,
    ) else {
        return not_found();
    };
    let meta = serde_json::json!({
        "title": title,
        "url": path,
        "domain": site.get::<&str, _>("domain"),
        "base_url": base_url,
        "site_title": site.get::<&str, _>("site_title"),
        "language": site.get::<&str, _>("site_language"),
        "fields": {},
    });
    let analytics = super::plugins::theme_hooks(pool, workspace_id, &meta, &mut page).await;
    let mut response = (axum::http::StatusCode::NOT_FOUND, Html(page)).into_response();
    if let Some(nonce) = analytics {
        response.extensions_mut().insert(nonce);
    }
    response
}

pub(super) fn host(headers: &HeaderMap, uri: &Uri) -> Option<String> {
    if headers.get_all(header::HOST).iter().count() > 1 {
        return None;
    }
    let raw = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .or_else(|| uri.authority().map(Authority::as_str))?;
    if raw.len() > 300 || raw.contains('@') {
        return None;
    }
    let authority: Authority = raw.parse().ok()?;
    if uri
        .authority()
        .is_some_and(|other| !other.as_str().eq_ignore_ascii_case(authority.as_str()))
    {
        return None;
    }
    Some(authority.host().trim_end_matches('.').to_ascii_lowercase())
}

pub(super) const RESERVED_ROOT_SLUGS: &[&str] = &[
    "ord-manage",
    "ord-forms",
    "plugins",
    "health",
    "dashboard",
    "account",
    "login",
    "register",
    "logout",
    "workspaces",
    "content-types",
    "customizer",
    "media",
    "menus",
    "themes",
    "auth",
];

const LEGACY_ADMIN_SEGMENTS: &[&str] = &[
    "dashboard",
    "account",
    "login",
    "register",
    "logout",
    "workspaces",
    "content-types",
    "customizer",
    "media",
    "menus",
    "themes",
    "auth",
];

pub(super) async fn public_by_domain(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Response {
    if let Some(segment) = uri.path().split('/').nth(1)
        && LEGACY_ADMIN_SEGMENTS.contains(&segment)
    {
        let target = format!(
            "/ord-manage{}",
            uri.path_and_query().map_or("", |query| query.as_str())
        );
        return Redirect::to(&target).into_response();
    }
    let Some(domain) = host(&headers, &uri) else {
        return not_found();
    };
    let is_sitemap = sitemap::is_path(uri.path());
    let is_site_file = is_sitemap || matches!(uri.path(), "/robots.txt" | "/llms.txt");
    if uri.path() != "/" && !is_site_file && split_path(uri.path().trim_end_matches('/')).is_none()
    {
        return not_found();
    }
    let sites = match sqlx::query(&crate::db::sql(
        "SELECT id FROM workspaces WHERE domain = ? LIMIT 2",
    ))
    .bind(domain)
    .fetch_all(&state.pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    if is_site_file {
        let workspace_id = match sites.as_slice() {
            [site] => Some(site.get("id")),
            [] => {
                // Local/dev hosts (e.g. 127.0.0.1) match no configured domain;
                // serve the file anyway when there is only one workspace.
                match sqlx::query_scalar::<_, u64>(&crate::db::sql(
                    "SELECT id FROM workspaces LIMIT 2",
                ))
                .fetch_all(&state.pool)
                .await
                {
                    Ok(ids) if ids.len() == 1 => ids.into_iter().next(),
                    Ok(_) => None,
                    Err(_) => return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                }
            }
            _ => None,
        };
        let Some(workspace_id) = workspace_id else {
            return not_found();
        };
        let base = base_url(&state, &headers);
        return if is_sitemap {
            sitemap(&state.pool, workspace_id, &base, uri.path()).await
        } else if uri.path() == "/robots.txt" {
            robots(&state.pool, workspace_id, &base).await
        } else {
            llms(&state.pool, workspace_id, &base).await
        };
    }
    if sites.len() != 1 {
        return not_found();
    }
    public_entry(
        &state.pool,
        sites[0].get("id"),
        uri.path(),
        &headers,
        &base_url(&state, &headers),
        &uri,
        peer.map(|Extension(ConnectInfo(peer))| peer),
    )
    .await
}

async fn sitemap(pool: &MySqlPool, workspace_id: u64, request_base: &str, path: &str) -> Response {
    match super::plugins::sitemap_xml(pool, workspace_id, request_base, path).await {
        Ok(Some(xml)) => (
            [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
            xml,
        )
            .into_response(),
        Ok(None) => themed_not_found(pool, workspace_id, path, request_base).await,
        Err(_) => axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Serves `/robots.txt` when an active plugin implements the `robots` hook.
async fn robots(pool: &MySqlPool, workspace_id: u64, request_base: &str) -> Response {
    let site = match sqlx::query(&crate::db::sql(
        "SELECT domain, noindex FROM workspaces WHERE id = ?",
    ))
    .bind(workspace_id)
    .fetch_one(pool)
    .await
    {
        Ok(site) => site,
        Err(_) => return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let domain = site.get::<Option<&str>, _>("domain").unwrap_or_default();
    let base = if domain.is_empty() {
        request_base.trim_end_matches('/').to_owned()
    } else {
        format!("https://{domain}")
    };
    let data = serde_json::json!({ "domain": base });
    match super::plugins::robots_txt(
        pool,
        workspace_id,
        &data,
        site.get::<i32, _>("noindex") != 0,
    )
    .await
    {
        Some(text) => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response(),
        None => themed_not_found(pool, workspace_id, "/robots.txt", request_base).await,
    }
}

async fn llms(pool: &MySqlPool, workspace_id: u64, request_base: &str) -> Response {
    let site = match sqlx::query(&crate::db::sql(
        "SELECT domain, site_title, homepage_entry_id, noindex FROM workspaces WHERE id = ?",
    ))
    .bind(workspace_id)
    .fetch_one(pool)
    .await
    {
        Ok(site) => site,
        Err(_) => return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let domain = site.get::<Option<String>, _>("domain").unwrap_or_default();
    let base = if domain.is_empty() {
        request_base.trim_end_matches('/').to_owned()
    } else {
        format!("https://{domain}")
    };
    let rows = match sqlx::query(&crate::db::sql(
        "SELECT e.id, e.title, e.slug, t.permalink_pattern, t.permalink_slash FROM content_entries e JOIN content_types t ON t.id = e.content_type_id WHERE t.workspace_id = ? AND e.status = 'published' AND e.hidden = 0 ORDER BY e.title, e.id LIMIT 100",
    ))
    .bind(workspace_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let homepage = site.get::<Option<u64>, _>("homepage_entry_id");
    let entries = rows
        .iter()
        .filter_map(|row| {
            let path = if Some(row.get::<u64, _>("id")) == homepage {
                "/".to_owned()
            } else {
                let mut path = row
                    .get::<Option<String>, _>("permalink_pattern")?
                    .replace("{slug}", row.get::<&str, _>("slug"));
                if row.get::<i32, _>("permalink_slash") != 0 {
                    path.push('/');
                }
                path
            };
            if path.is_empty() {
                return None;
            }
            Some(serde_json::json!({
                "title": row.get::<&str, _>("title"),
                "url": format!("{base}{path}"),
            }))
        })
        .collect::<Vec<_>>();
    let data = serde_json::json!({
        "domain": base,
        "site_title": site.get::<&str, _>("site_title"),
        "entries": entries,
    });
    match super::plugins::llms_txt(
        pool,
        workspace_id,
        &data,
        site.get::<i32, _>("noindex") != 0,
    )
    .await
    {
        Some(text) => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response(),
        None => themed_not_found(pool, workspace_id, "/llms.txt", request_base).await,
    }
}

pub(super) async fn public_home(
    state: &AppState,
    headers: &HeaderMap,
    uri: &Uri,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    let domain = host(headers, uri)?;
    let sites = sqlx::query(&crate::db::sql(
        "SELECT id FROM workspaces WHERE domain = ? LIMIT 2",
    ))
    .bind(domain)
    .fetch_all(&state.pool)
    .await
    .ok()?;
    Some(match sites.as_slice() {
        [site] => {
            public_entry(
                &state.pool,
                site.get("id"),
                "/",
                headers,
                &base_url(&state, headers),
                uri,
                peer,
            )
            .await
        }
        [] => return None,
        _ => not_found(),
    })
}

async fn preview_home(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(workspace_id): Path<u64>,
    uri: Uri,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Response {
    public_entry(
        &state.pool,
        workspace_id,
        "/",
        &headers,
        &base_url(&state, &headers),
        &uri,
        peer.map(|Extension(ConnectInfo(peer))| peer),
    )
    .await
}

async fn public_preview(
    State(state): State<AppState>,
    Path((workspace_id, path)): Path<(u64, String)>,
    headers: HeaderMap,
    uri: Uri,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Response {
    if uri.path().contains('%') {
        return themed_not_found(
            &state.pool,
            workspace_id,
            &format!("/{path}"),
            &base_url(&state, &headers),
        )
        .await;
    }
    let public_path = format!("/{path}");
    if sitemap::is_path(&public_path) {
        return sitemap(
            &state.pool,
            workspace_id,
            &base_url(&state, &headers),
            &public_path,
        )
        .await;
    }
    if path == "robots.txt" {
        return robots(&state.pool, workspace_id, &base_url(&state, &headers)).await;
    }
    if path == "llms.txt" {
        return llms(&state.pool, workspace_id, &base_url(&state, &headers)).await;
    }
    public_entry(
        &state.pool,
        workspace_id,
        &public_path,
        &headers,
        &base_url(&state, &headers),
        &uri,
        peer.map(|Extension(ConnectInfo(peer))| peer),
    )
    .await
}

fn split_path(path: &str) -> Option<(String, &str)> {
    let (prefix, slug) = path.rsplit_once('/')?;
    let pattern = format!("{prefix}/{{slug}}");
    (valid_pattern(&pattern) && valid_slug(slug)).then_some((pattern, slug))
}

pub(super) fn base_url(state: &AppState, headers: &HeaderMap) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|host| {
            !host.is_empty()
                && host.len() <= 300
                && host
                    .bytes()
                    .all(|c| !c.is_ascii_whitespace() && !c.is_ascii_control())
        });
    let Some(host) = host else {
        return String::new();
    };
    let scheme = if state.secure_cookies {
        "https"
    } else {
        "http"
    };
    format!("{scheme}://{host}")
}

/// Only published, routable ancestors belong in a breadcrumb trail.
async fn schema_breadcrumbs(
    pool: &MySqlPool,
    workspace_id: u64,
    path: &str,
    title: &str,
) -> Vec<serde_json::Value> {
    let rows = sqlx::query(&crate::db::sql(
        "SELECT e.id, e.title, e.slug, t.permalink_pattern, t.permalink_slash, w.homepage_entry_id FROM content_entries e JOIN content_types t ON t.id = e.content_type_id JOIN workspaces w ON w.id = t.workspace_id WHERE t.workspace_id = ? AND e.status = 'published' AND e.hidden = 0 AND (e.id = w.homepage_entry_id OR LOCATE(CONCAT(REPLACE(t.permalink_pattern, '{slug}', e.slug), '/'), ?) = 1)",
    ))
    .bind(workspace_id)
    .bind(path)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let mut ancestors = rows
        .into_iter()
        .filter_map(|row| {
            let is_home =
                row.get::<Option<u64>, _>("homepage_entry_id") == Some(row.get::<u64, _>("id"));
            let url = if is_home {
                "/".to_owned()
            } else {
                let pattern = row.get::<Option<String>, _>("permalink_pattern")?;
                let mut url = pattern.replace("{slug}", row.get::<&str, _>("slug"));
                if row.get::<i32, _>("permalink_slash") != 0 {
                    url.push('/');
                }
                url
            };
            if url == path || !path.starts_with(&url) || url.is_empty() {
                return None;
            }
            Some((url, row.get::<String, _>("title")))
        })
        .collect::<Vec<_>>();
    ancestors.sort_by_key(|(url, _)| url.len());
    let mut breadcrumbs = ancestors
        .into_iter()
        .map(|(url, name)| serde_json::json!({"url": url, "name": name}))
        .collect::<Vec<_>>();
    breadcrumbs.push(serde_json::json!({"url": path, "name": title}));
    breadcrumbs
}

fn entry_date_for_row(entry: &sqlx::mysql::MySqlRow, page: &sqlx::mysql::MySqlRow) -> String {
    entry_date(
        entry.get::<&str, _>("created"),
        page.get::<&str, _>("timezone"),
        page.get::<&str, _>("date_format"),
    )
    .unwrap_or_default()
}

/// `"weekday|minutes"` marker for `{{field:key:open}}` — the workspace-local
/// day-of-week (0 = maandag) and minutes since midnight. Empty when the saved
/// timezone cannot be parsed, which keeps the badge hidden.
fn now_marker(timezone: &str) -> String {
    let Ok(tz) = timezone.parse::<chrono_tz::Tz>() else {
        return String::new();
    };
    use chrono::{Datelike, Timelike};
    let now: chrono::DateTime<chrono::Utc> = std::time::SystemTime::now().into();
    let now = now.with_timezone(&tz);
    format!(
        "{}|{}",
        now.weekday().num_days_from_monday(),
        now.hour() * 60 + now.minute()
    )
}

/// Maps a `collection_query` result row to a loop entry; `page` supplies the
/// workspace's timezone/date_format for `{{date}}`.
fn collection_entry(
    entry: &sqlx::mysql::MySqlRow,
    page: &sqlx::mysql::MySqlRow,
    collection: &super::themes::CollectionQuery,
) -> Option<super::themes::Entry> {
    let slug = entry.get::<Option<&str>, _>("slug")?;
    let url = entry_url(
        entry.get::<&str, _>("permalink_pattern"),
        slug,
        entry.get::<i32, _>("permalink_slash") != 0,
    )?;
    let fields = serde_json::from_str(entry.get::<&str, _>("data")).ok()?;
    Some(super::themes::Entry {
        vars: HashMap::from([
            ("title".into(), web::escape(entry.get::<&str, _>("title"))),
            ("slug".into(), web::escape(slug)),
            ("url".into(), web::escape(&url)),
            ("date".into(), web::escape(&entry_date_for_row(entry, page))),
            ("now".into(), now_marker(page.get::<&str, _>("timezone"))),
        ]),
        fields,
        collection: Some(collection.clone()),
    })
}

fn entry_date(timestamp: &str, timezone: &str, date_key: &str) -> Option<String> {
    let format = workspaces::DATE_FORMATS
        .iter()
        .find(|(key, _, _)| *key == date_key)?
        .2;
    let timestamp = chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%dT%H:%M:%SZ").ok()?;
    let timezone = timezone.parse::<chrono_tz::Tz>().ok()?;
    Some(
        timestamp
            .and_utc()
            .with_timezone(&timezone)
            .format(format)
            .to_string(),
    )
}

fn search_query(uri: &Uri) -> Result<String, ()> {
    let mut values = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .filter(|(key, _)| key == "q");
    let Some((_, value)) = values.next() else {
        return Ok(String::new());
    };
    let terms = value.split_whitespace().collect::<Vec<_>>();
    if values.next().is_some() || value.chars().count() > 120 || terms.len() > 12 {
        return Err(());
    }
    Ok(terms.join(" "))
}

fn search_pattern(term: &str) -> String {
    let literal = term
        .replace('!', "!!")
        .replace('%', "!%")
        .replace('_', "!_");
    format!("%{literal}%")
}

fn requested_page(uri: &Uri) -> Result<u32, ()> {
    let mut page = None;
    for (key, value) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        if key == "page" {
            if page.is_some() || value.is_empty() || !value.bytes().all(|c| c.is_ascii_digit()) {
                return Err(());
            }
            page = Some(
                value
                    .parse::<u32>()
                    .ok()
                    .filter(|page| *page > 0)
                    .ok_or(())?,
            );
        }
    }
    Ok(page.unwrap_or(1))
}

// `?sort=az|za` reorders the page's single paginated collection loop by title.
fn requested_sort(uri: &Uri) -> Option<&'static str> {
    url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .find(|(key, _)| key == "sort")
        .and_then(|(_, value)| match value.as_ref() {
            "az" => Some("az"),
            "za" => Some("za"),
            _ => None,
        })
}

fn page_url(uri: &Uri, page: u64) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        if key != "page" {
            query.append_pair(&key, &value);
        }
    }
    if page > 1 {
        query.append_pair("page", &page.to_string());
    }
    let query = query.finish();
    if query.is_empty() {
        uri.path().to_owned()
    } else {
        format!("{}?{query}", uri.path())
    }
}

fn pagination_values(uri: &Uri, page: u32, total: u64, per_page: u8) -> HashMap<String, String> {
    let pages = total.div_ceil(u64::from(per_page)).max(1);
    let current = u64::from(page);
    let mut links = String::new();
    let mut previous = 0;
    for number in std::iter::once(1)
        .chain(
            current.saturating_sub(2).max(2)
                ..=current.saturating_add(2).min(pages.saturating_sub(1)),
        )
        .chain((pages > 1).then_some(pages))
    {
        if previous > 0 && number > previous + 1 {
            links.push_str(r#"<span class="pagination-gap" aria-hidden="true">&hellip;</span>"#);
        }
        if number == current {
            links.push_str(&format!(
                r#"<span class="pagination-link" aria-current="page">{number}</span>"#
            ));
        } else {
            let url = web::escape(&page_url(uri, number));
            links.push_str(&format!(
                r#"<a class="pagination-link" href="{url}">{number}</a>"#
            ));
        }
        previous = number;
    }
    HashMap::from([
        ("pagination".into(), (pages > 1).to_string()),
        ("pagination_links".into(), links),
        ("pagination_page".into(), current.to_string()),
        ("pagination_pages".into(), pages.to_string()),
        ("results_empty".into(), (total == 0).to_string()),
        ("results_total".into(), total.to_string()),
        (
            "pagination_previous_url".into(),
            if current > 1 {
                web::escape(&page_url(uri, current - 1))
            } else {
                String::new()
            },
        ),
        (
            "pagination_next_url".into(),
            if current < pages {
                web::escape(&page_url(uri, current + 1))
            } else {
                String::new()
            },
        ),
    ])
}

fn local_day(timezone: &str, instant: std::time::SystemTime) -> i32 {
    use chrono::Datelike;
    let now: chrono::DateTime<chrono::Utc> = instant.into();
    let tz = timezone.parse::<chrono_tz::Tz>().unwrap_or(chrono_tz::UTC);
    now.with_timezone(&tz).num_days_from_ce()
}

enum CollectionSelect {
    Count,
    Entries { day: i32 },
    Suggestions,
}

#[derive(Clone, Copy)]
struct CurrentEntry<'a> {
    id: u64,
    title: &'a str,
    fields: &'a HashMap<String, String>,
}

// Counts, results and suggestions share all visibility and field predicates.
fn collection_query<'a>(
    collection: &'a super::themes::CollectionQuery,
    workspace_id: u64,
    current: Option<CurrentEntry<'a>>,
    search: &'a str,
    sort: Option<&'static str>,
    select: CollectionSelect,
) -> QueryBuilder<'a, MySql> {
    let columns = match select {
        CollectionSelect::Count => "COUNT(*)",
        CollectionSelect::Suggestions => "e.title, e.slug, t.permalink_pattern, t.permalink_slash",
        CollectionSelect::Entries { .. } => {
            "e.title, e.slug, CAST(e.data AS CHAR) AS data, DATE_FORMAT(e.created_at, '%Y-%m-%dT%H:%i:%sZ') AS created, t.permalink_pattern, t.permalink_slash"
        }
    };
    let mut query = QueryBuilder::new(crate::db::sql(&format!(
        "SELECT {columns} FROM content_entries e JOIN content_types t ON t.id = e.content_type_id WHERE t.workspace_id = "
    )));
    query.push_bind(workspace_id)
        .push(" AND t.slug = ").push_bind(&collection.slug)
        .push(" AND e.status = 'published' AND t.permalink_pattern IS NOT NULL AND e.slug IS NOT NULL");
    // `hidden` opts a loop into listing entries without a public page; search
    // suggestions always skip them because their links would 404.
    if !collection.hidden || matches!(select, CollectionSelect::Suggestions) {
        query.push(" AND e.hidden = 0");
    }
    if let Some(filter) = &collection.filter {
        query
            .push(" AND COALESCE(JSON_UNQUOTE(JSON_EXTRACT(e.data, ")
            .push_bind(format!("$.{}", filter.key))
            .push(")), 'false') ");
        query.push(if filter.negated {
            "IN ('', 'false', '0', 'null')"
        } else {
            "NOT IN ('', 'false', '0', 'null')"
        });
    }
    if collection.related {
        query.push(crate::db::sql(" AND EXISTS (SELECT 1 FROM content_entry_relations r WHERE r.entry_id = e.id AND r.target_id = "))
            .push_bind(current.map(|entry| entry.id))
            .push(")");
    }
    // Keeps only entries that are the target of at least one relation from a
    // published, permalinked entry in the workspace — e.g. categories that
    // actually have companies (`collection:categories nonempty`).
    if collection.nonempty {
        query
            .push(crate::db::sql(
                " AND EXISTS (SELECT 1 FROM content_entry_relations r JOIN content_entries re ON re.id = r.entry_id JOIN content_types rt ON rt.id = re.content_type_id WHERE r.target_id = e.id AND rt.workspace_id = ",
            ))
            .push_bind(workspace_id)
            .push(crate::db::sql(
                " AND re.status = 'published' AND re.hidden = 0 AND rt.permalink_pattern IS NOT NULL AND re.slug IS NOT NULL)",
            ));
    }
    if let Some(key) = &collection.match_title {
        query
            .push(" AND LOWER(TRIM(COALESCE(JSON_UNQUOTE(JSON_EXTRACT(e.data, ")
            .push_bind(format!("$.{key}"))
            .push(")), ''))) = LOWER(TRIM(")
            .push_bind(current.map(|entry| entry.title))
            .push("))");
    }
    // Inverse of `match:` — keep entries whose title equals the current
    // entry's `key` field (e.g. `collection:city matchfield:stadsdeel`).
    if let Some(key) = &collection.match_field {
        let value = current
            .and_then(|entry| entry.fields.get(key))
            .map(String::as_str)
            .unwrap_or_default();
        query
            .push(" AND LOWER(TRIM(e.title)) = LOWER(TRIM(")
            .push_bind(value.to_owned())
            .push("))");
    }
    // Keeps other entries whose `key` field equals the current entry's
    // same-named field (e.g. `collection:companies same:stadsdeel`). The
    // current entry itself is excluded; a blank value matches nothing.
    if let Some(key) = &collection.same_field {
        let value = current
            .and_then(|entry| entry.fields.get(key))
            .map(|value| value.trim().to_owned())
            .unwrap_or_default();
        if let Some(current) = current.filter(|_| !value.is_empty()) {
            query
                .push(" AND LOWER(TRIM(COALESCE(JSON_UNQUOTE(JSON_EXTRACT(e.data, ")
                .push_bind(format!("$.{key}"))
                .push(")), ''))) = LOWER(TRIM(")
                .push_bind(value)
                .push(")) AND e.id <> ")
                .push_bind(current.id);
        } else {
            query.push(" AND 1 = 0");
        }
    }
    // LIKE with a Unicode collation matches e.g. "cafe" and "Cafés" on MariaDB too.
    if !collection.search_fields.is_empty() {
        for term in search.split_whitespace() {
            query.push(" AND CONVERT(CONCAT_WS(' '");
            for key in &collection.search_fields {
                if key == "title" {
                    query.push(", e.title");
                } else {
                    query
                        .push(", JSON_UNQUOTE(JSON_EXTRACT(e.data, ")
                        .push_bind(format!("$.{key}"))
                        .push("))");
                }
            }
            query
                .push(") USING utf8mb4) COLLATE utf8mb4_unicode_ci LIKE ")
                .push_bind(search_pattern(term))
                .push(" ESCAPE '!'");
        }
    }
    // Both the full results and the suggestion list use this ranking.
    if matches!(select, CollectionSelect::Count) {
        return query;
    }
    // Rotate a stable list of eligible IDs by one batch per local calendar
    // day. Window functions run after filtering and before LIMIT, so the
    // final batch wraps around without duplicates or a 50-entry cutoff.
    if collection.daily
        && let CollectionSelect::Entries { day } = select
    {
        query
            .push(" ORDER BY MOD(ROW_NUMBER() OVER (ORDER BY e.id) - 1 + ")
            .push_bind(i64::from(day) * i64::from(collection.limit))
            .push(", COUNT(*) OVER ())");
        return query;
    }
    // Only the page's paginated results loop follows the ?sort= request param;
    // other loops (header dropdowns, sidebars) keep their template order.
    let order_by = match (collection.paginated, sort) {
        (true, Some("az")) => "e.title ASC, e.id ASC",
        (true, Some("za")) => "e.title DESC, e.id DESC",
        _ => collection.order_by(),
    };
    if !collection.search_fields.is_empty() {
        query
            .push(" ORDER BY e.title = ")
            .push_bind(search)
            .push(" DESC, e.title LIKE ")
            .push_bind(search_pattern(search))
            .push(" ESCAPE '!' DESC, ")
            .push(order_by);
    } else {
        query.push(" ORDER BY ").push(order_by);
    }
    query
}

async fn search_suggestions(
    pool: &MySqlPool,
    workspace_id: u64,
    collection: &super::themes::CollectionQuery,
    current: CurrentEntry<'_>,
    search: &str,
    preview_prefix: &str,
) -> Response {
    if search.chars().count() < 2 {
        return axum::Json(Vec::<serde_json::Value>::new()).into_response();
    }
    let mut query = collection_query(
        collection,
        workspace_id,
        Some(current),
        search,
        None,
        CollectionSelect::Suggestions,
    );
    query
        .push(" LIMIT ")
        .push_bind(u32::from(collection.limit.min(5)));
    let rows = match query.build().fetch_all(pool).await {
        Ok(rows) => rows,
        Err(_) => return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let suggestions: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            let path = entry_url(
                row.get("permalink_pattern"),
                row.get("slug"),
                row.get::<i32, _>("permalink_slash") != 0,
            )?;
            Some(serde_json::json!({
                "title": row.get::<&str, _>("title"),
                "url": format!("{preview_prefix}{path}"),
            }))
        })
        .collect();
    axum::Json(suggestions).into_response()
}

#[allow(clippy::too_many_arguments)]
async fn public_entry(
    pool: &MySqlPool,
    workspace_id: u64,
    path: &str,
    headers: &HeaderMap,
    base_url: &str,
    uri: &Uri,
    peer: Option<SocketAddr>,
) -> Response {
    let (row, pattern) = if path == "/" {
        let homepage: Option<u64> = match sqlx::query_scalar(&crate::db::sql(
            "SELECT homepage_entry_id FROM workspaces WHERE id = ?",
        ))
        .bind(workspace_id)
        .fetch_optional(pool)
        .await
        {
            Ok(row) => row.flatten(),
            Err(_) => return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
        let Some(entry_id) = homepage else {
            return themed_not_found(pool, workspace_id, path, base_url).await;
        };
        let row = match sqlx::query(&crate::db::sql("SELECT e.id AS entry_id, e.title, e.hidden, e.template, CAST(e.data AS CHAR) AS data, e.slug, DATE_FORMAT(e.created_at, '%Y-%m-%dT%H:%i:%sZ') AS created, DATE_FORMAT(e.updated_at, '%Y-%m-%dT%H:%i:%sZ') AS updated, t.id AS collection_id, t.theme AS collection_theme, t.slug AS collection_slug, t.permalink_pattern, t.permalink_slash, w.site_title, w.site_language, w.noindex, w.domain, w.timezone, w.date_format FROM content_entries e JOIN content_types t ON t.id = e.content_type_id JOIN workspaces w ON w.id = t.workspace_id WHERE e.id = ? AND t.workspace_id = ? AND e.status = 'published'"))
            .bind(entry_id).bind(workspace_id).fetch_optional(pool).await {
            Ok(Some(row)) => row,
            Ok(None) => return themed_not_found(pool, workspace_id, path, base_url).await,
            Err(_) => return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
        let pattern: String = row
            .get::<Option<String>, _>("permalink_pattern")
            .unwrap_or_default();
        (row, pattern)
    } else {
        let trimmed = path.trim_end_matches('/');
        let Some((pattern, slug)) = split_path(trimmed) else {
            return themed_not_found(pool, workspace_id, path, base_url).await;
        };
        let row = match sqlx::query(&crate::db::sql("SELECT e.id AS entry_id, e.title, e.hidden, e.template, CAST(e.data AS CHAR) AS data, e.slug, DATE_FORMAT(e.created_at, '%Y-%m-%dT%H:%i:%sZ') AS created, DATE_FORMAT(e.updated_at, '%Y-%m-%dT%H:%i:%sZ') AS updated, t.id AS collection_id, t.theme AS collection_theme, t.slug AS collection_slug, t.permalink_slash, w.site_title, w.site_language, w.noindex, w.domain, w.timezone, w.date_format FROM content_entries e JOIN content_types t ON t.id = e.content_type_id JOIN workspaces w ON w.id = t.workspace_id WHERE w.id = ? AND t.permalink_pattern = ? AND e.slug = ? AND e.status = 'published'"))
            .bind(workspace_id).bind(&pattern).bind(slug).fetch_optional(pool).await {
            Ok(Some(row)) => row,
            Ok(None) => return themed_not_found(pool, workspace_id, path, base_url).await,
            Err(_) => return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
        let canonical = if row.get::<i32, _>("permalink_slash") != 0 {
            format!("{trimmed}/")
        } else {
            trimmed.to_owned()
        };
        if path != canonical {
            let canonical = format!(
                "{}{}",
                &uri.path()[..uri.path().len() - path.len()],
                canonical
            );
            let target = match uri.query() {
                Some(query) => format!("{canonical}?{query}"),
                None => canonical,
            };
            return Redirect::permanent(&target).into_response();
        }
        (row, pattern)
    };
    if row.get::<i32, _>("hidden") != 0 {
        return themed_not_found(pool, workspace_id, path, base_url).await;
    }
    let mut values: HashMap<String, String> = match serde_json::from_str(row.get::<&str, _>("data"))
    {
        Ok(values) => values,
        Err(_) => return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let mut title_raw = row.get::<String, _>("title");
    let plugin_payload = super::plugins::transform(
        pool,
        workspace_id,
        "content.before_render",
        serde_json::json!({
            "title": title_raw,
            "slug": row.get::<&str, _>("slug"),
            "data": values.clone(),
        }),
    )
    .await;
    if let Some(data) = plugin_payload.get("data").and_then(|d| d.as_object()) {
        values = data
            .iter()
            .map(|(key, value)| {
                (
                    key.clone(),
                    value
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| value.to_string()),
                )
            })
            .collect();
    }
    if let Some(title) = plugin_payload.get("title").and_then(|t| t.as_str()) {
        title_raw = title.to_owned();
    }
    let sort = requested_sort(uri);
    let fields = match sqlx::query(&crate::db::sql(
        "SELECT label, field_key, kind FROM content_fields WHERE content_type_id = ? ORDER BY id",
    ))
    .bind(row.get::<u64, _>("collection_id"))
    .fetch_all(pool)
    .await
    {
        Ok(fields) => fields,
        Err(_) => return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let mut theme = super::themes::resolved_theme(
        pool,
        workspace_id,
        row.get::<Option<String>, _>("collection_theme"),
    )
    .await;
    let search = if path == "/"
        && uri.query().is_some()
        && let Some(theme) = theme.as_mut()
        && url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
            .any(|(key, value)| key == "q" && !value.trim().is_empty())
        && theme.select_search()
    {
        match search_query(uri) {
            Ok(query) => query,
            Err(()) => return axum::http::StatusCode::BAD_REQUEST.into_response(),
        }
    } else {
        String::new()
    };
    let preview = format!("/sites/{workspace_id}");
    let is_preview = uri.path() == preview
        || uri
            .path()
            .strip_prefix(&preview)
            .is_some_and(|s| s.starts_with('/'));
    let home_url = if is_preview { preview.as_str() } else { "/" };
    let fallback_blocks = HashMap::new();
    let block_templates = theme
        .as_ref()
        .map_or(&fallback_blocks, |theme| &theme.blocks);
    // Collections are resolved before the entry body so `{{#each collection:…}}`
    // loops inside block partials render the same entries as template loops.
    let mut collection_entries: Vec<super::themes::Entry> = Vec::new();
    let mut pagination: HashMap<String, String> = HashMap::new();
    let mut menus = HashMap::new();
    let mut site_values = HashMap::new();
    let mut site_html_fields = std::collections::HashSet::new();
    let empty_plugins = HashMap::new();
    if let Some(theme) = &theme {
        let collections = super::themes::referenced_collections(
            theme,
            row.get::<Option<&str>, _>("collection_slug"),
            row.get::<&str, _>("slug"),
            row.get::<&str, _>("template"),
            &super::themes::used_block_types(&values),
        );
        let collections: Vec<_> = collections
            .into_iter()
            .filter(|c| c.search_fields.is_empty() || !search.is_empty())
            .collect();
        let paginated_count = collections
            .iter()
            .filter(|collection| collection.paginated)
            .count();
        if paginated_count > 1 {
            return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        let current = CurrentEntry {
            id: row.get("entry_id"),
            title: &title_raw,
            fields: &values,
        };
        // A typeahead request only needs the main search loop. Skip counts,
        // unrelated collections, and rendering the page and its plugins.
        if !search.is_empty()
            && url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                .any(|(key, value)| key == "ord_suggest" && value == "1")
            && let Some(collection) = collections
                .iter()
                .find(|c| c.paginated && c.search_fields.iter().any(|field| field == "title"))
        {
            return search_suggestions(
                pool,
                workspace_id,
                collection,
                current,
                &search,
                if is_preview { &preview } else { "" },
            )
            .await;
        }
        let requested_page = if paginated_count == 0 {
            1
        } else {
            match requested_page(uri) {
                Ok(page) => page,
                Err(()) => return axum::http::StatusCode::BAD_REQUEST.into_response(),
            }
        };
        let day = local_day(row.get("timezone"), std::time::SystemTime::now());
        for collection in collections {
            let skip = if collection.paginated {
                let total = match collection_query(
                    &collection,
                    workspace_id,
                    Some(current),
                    &search,
                    sort,
                    CollectionSelect::Count,
                )
                .build_query_scalar::<i64>()
                .fetch_one(pool)
                .await
                {
                    Ok(total) => total as u64,
                    Err(_) => {
                        return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                };
                let pages = total.div_ceil(u64::from(collection.limit)).max(1);
                if u64::from(requested_page) > pages {
                    return themed_not_found(pool, workspace_id, path, base_url).await;
                }
                pagination = pagination_values(uri, requested_page, total, collection.limit);
                u64::from(requested_page - 1) * u64::from(collection.limit)
            } else {
                u64::from(collection.skip)
            };
            let mut query = collection_query(
                &collection,
                workspace_id,
                Some(current),
                &search,
                sort,
                CollectionSelect::Entries { day },
            );
            query
                .push(" LIMIT ")
                .push_bind(u32::from(collection.limit))
                .push(" OFFSET ")
                .push_bind(skip);
            let rows = match query.build().fetch_all(pool).await {
                Ok(rows) => rows,
                Err(_) => return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            };
            collection_entries.extend(
                rows.iter()
                    .filter_map(|entry| collection_entry(entry, &row, &collection))
                    .map(|mut entry| {
                        if is_preview
                            && !collection.search_fields.is_empty()
                            && let Some(url) = entry.vars.get_mut("url")
                        {
                            url.insert_str(0, &preview);
                        }
                        entry
                    }),
            );
        }
        menus = super::menus::rendered_menus(pool, workspace_id).await;
        (site_values, site_html_fields) = super::customizer::site_values(pool, workspace_id).await;
    }
    let block_scope = super::themes::BlockScope {
        entries: &collection_entries,
        menus: &menus,
        site: &site_values,
        site_html: &site_html_fields,
        plugins: &empty_plugins,
        vars: &pagination,
    };
    let mut body = String::new();
    let mut html_fields = std::collections::HashSet::new();
    let mut block_fields = Vec::new();
    for field in fields {
        let key: &str = field.get("field_key");
        let kind: &str = field.get("kind");
        if kind == "rich_text" {
            html_fields.insert(key.to_owned());
        } else if kind == "blocks" {
            block_fields.push(key.to_owned());
        }
        let Some(value) = values.get(key).filter(|value| !value.is_empty()) else {
            continue;
        };
        if kind == "blocks" {
            let rendered = super::themes::render_blocks(value, block_templates, &block_scope);
            body.push_str(&format!(
                "<div><dd class=\"entry-blocks\">{rendered}</dd></div>"
            ));
            values.insert(key.to_owned(), rendered);
            html_fields.insert(key.to_owned());
            continue;
        }
        let label = web::escape(field.get::<&str, _>("label"));
        if kind == "media" {
            let url = web::escape(value);
            let filename = value.rsplit('/').next().unwrap_or(value.as_str());
            let image = filename.rsplit_once('.').is_some_and(|(_, extension)| {
                matches!(
                    extension.to_ascii_lowercase().as_str(),
                    "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "avif" | "bmp" | "ico"
                )
            });
            let rendered = if image {
                format!(r#"<img src="{url}" alt="{label}" loading="lazy">"#)
            } else {
                format!(r#"<a href="{url}">{}</a>"#, web::escape(filename))
            };
            body.push_str(&format!(
                r#"<div><dd class="entry-media">{rendered}</dd></div>"#
            ));
            continue;
        }
        let value = if kind == "boolean" {
            if value == "true" {
                "Yes".into()
            } else {
                "No".into()
            }
        } else if kind == "rich_text" {
            value.clone()
        } else {
            web::escape(value)
        };
        body.push_str(&format!("<div><dt>{label}</dt><dd>{value}</dd></div>"));
    }
    let title = web::escape(&title_raw);
    let site = web::escape(row.get::<&str, _>("site_title"));
    let language = web::escape(row.get::<&str, _>("site_language"));
    let robots = if !search.is_empty() || row.get::<i32, _>("noindex") != 0 {
        r#"<meta name="robots" content="noindex, nofollow">"#
    } else {
        ""
    };
    let mut page = if let Some(theme) = theme {
        let siblings = if super::themes::uses_siblings(
            &theme,
            row.get::<Option<&str>, _>("collection_slug"),
            row.get::<&str, _>("slug"),
            row.get::<&str, _>("template"),
        ) {
            sqlx::query(&crate::db::sql("SELECT title, slug, CAST(data AS CHAR) AS data, DATE_FORMAT(created_at, '%Y-%m-%dT%H:%i:%sZ') AS created FROM content_entries WHERE content_type_id = ? AND status = 'published' AND hidden = 0 ORDER BY updated_at DESC, id DESC LIMIT 50"))
                .bind(row.get::<u64, _>("collection_id"))
                .fetch_all(pool)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut entries: Vec<super::themes::Entry> = siblings
            .iter()
            .filter_map(|entry| {
                let slug = entry.get::<Option<&str>, _>("slug")?;
                let mut fields: HashMap<String, String> =
                    serde_json::from_str(entry.get::<&str, _>("data")).ok()?;
                for key in &block_fields {
                    if let Some(data) = fields.get(key).filter(|data| !data.trim().is_empty()) {
                        fields.insert(
                            key.clone(),
                            super::themes::render_blocks(data, &theme.blocks, &block_scope),
                        );
                    }
                }
                Some(super::themes::Entry {
                    vars: HashMap::from([
                        ("title".into(), web::escape(entry.get::<&str, _>("title"))),
                        ("slug".into(), web::escape(slug)),
                        (
                            "url".into(),
                            web::escape(
                                &entry_url(
                                    &pattern,
                                    slug,
                                    row.get::<i32, _>("permalink_slash") != 0,
                                )
                                .unwrap_or_default(),
                            ),
                        ),
                        (
                            "is_current".into(),
                            (slug == row.get::<&str, _>("slug")).to_string(),
                        ),
                        ("date".into(), web::escape(&entry_date_for_row(entry, &row))),
                        ("now".into(), now_marker(row.get::<&str, _>("timezone"))),
                    ]),
                    fields,
                    collection: None,
                })
            })
            .collect();
        entries.extend(collection_entries);
        let mut vars = HashMap::from([
            ("title".into(), title.clone()),
            ("site_title".into(), site.clone()),
            ("language".into(), language.clone()),
            ("robots".into(), robots.into()),
            ("slug".into(), web::escape(row.get::<&str, _>("slug"))),
            ("url".into(), web::escape(path)),
            ("home_url".into(), home_url.to_owned()),
            ("search_query".into(), web::escape(&search)),
            ("is_search".into(), (!search.is_empty()).to_string()),
            ("domain".into(), web::escape(row.get::<&str, _>("domain"))),
            (
                "date".into(),
                web::escape(
                    &entry_date(
                        row.get::<&str, _>("created"),
                        row.get::<&str, _>("timezone"),
                        row.get::<&str, _>("date_format"),
                    )
                    .unwrap_or_default(),
                ),
            ),
            ("now".into(), now_marker(row.get::<&str, _>("timezone"))),
        ]);
        vars.extend(pagination);
        vars.extend([
            ("sort_az".into(), (sort == Some("az")).to_string()),
            ("sort_za".into(), (sort == Some("za")).to_string()),
        ]);
        let plugin_vars = super::plugins::template_vars(
            pool,
            workspace_id,
            &serde_json::json!({
                "title": title_raw,
                "slug": row.get::<&str, _>("slug"),
                "url": path,
                "fields": values,
            }),
        )
        .await;
        super::themes::render_entry(
            &theme,
            row.get::<Option<&str>, _>("collection_slug"),
            row.get::<&str, _>("slug"),
            row.get::<&str, _>("template"),
            &vars,
            &body,
            &values,
            &html_fields,
            &entries,
            &menus,
            &site_values,
            &site_html_fields,
            &plugin_vars,
        )
    } else {
        format!(
            r#"<!doctype html><html lang="{language}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">{robots}<title>{title} · {site}</title><link rel="stylesheet" href="/assets/site.css"></head><body><main class="public-main"><article class="card public-article"><p class="eyebrow">{site}</p><h1>{title}</h1><dl>{body}</dl></article></main></body></html>"#
        )
    };
    let analytics = {
        let breadcrumbs = schema_breadcrumbs(pool, workspace_id, path, &title_raw).await;
        let meta = serde_json::json!({
            "title": title_raw,
            "slug": row.get::<&str, _>("slug"),
            "url": path,
            "domain": row.get::<&str, _>("domain"),
            "base_url": base_url,
            "site_title": row.get::<&str, _>("site_title"),
            "language": row.get::<&str, _>("site_language"),
            "created": row.get::<&str, _>("created"),
            "updated": row.get::<&str, _>("updated"),
            "breadcrumbs": breadcrumbs,
            "fields": values,
        });
        super::plugins::theme_hooks(pool, workspace_id, &meta, &mut page).await
    };
    let page = match admin_bar(pool, headers, workspace_id, &site, &row).await {
        Some(bar) => inject_admin_bar(&page, &bar),
        None => page,
    };
    let mut response = super::plugins::forms::embed(
        pool,
        workspace_id,
        headers,
        base_url.starts_with("https://"),
        page,
        peer,
    )
    .await;
    if let Some(nonce) = analytics {
        response.extensions_mut().insert(nonce);
    }
    response
}

async fn admin_bar(
    pool: &MySqlPool,
    headers: &HeaderMap,
    workspace_id: u64,
    site_title: &str,
    row: &sqlx::mysql::MySqlRow,
) -> Option<String> {
    let token = super::session_token(headers)?;
    let active: Option<i64> = sqlx::query_scalar(&crate::db::sql("SELECT IFNULL(u.current_workspace_id = w.id, 0) FROM sessions s JOIN users u ON u.id = s.user_id JOIN workspaces w ON w.owner_id = u.id WHERE s.token_hash = ? AND s.expires_at > UTC_TIMESTAMP() AND w.id = ?"))
        .bind(super::token_hash(token)).bind(workspace_id).fetch_optional(pool).await.ok().flatten();
    let active = active? != 0;
    let go = |path: String| {
        if active {
            path
        } else {
            format!("/ord-manage/workspaces/{workspace_id}?next={path}")
        }
    };
    let edit = go(format!(
        "/ord-manage/content-types/{}/entries/{}/edit",
        row.get::<u64, _>("collection_id"),
        row.get::<u64, _>("entry_id")
    ));
    let customizer = go("/ord-manage/customizer".into());
    let settings = go(format!("/ord-manage/workspaces/{workspace_id}/edit"));
    let site_url = match row.get::<&str, _>("domain") {
        "" => format!("/sites/{workspace_id}"),
        domain => format!("https://{domain}/"),
    };
    let noindex = if row.get::<i32, _>("noindex") != 0 {
        r#"<span class="ord-admin-flag" title="Search engines are asked not to index this site">noindex</span>"#
    } else {
        ""
    };
    Some(format!(
        r#"<div id="ord-admin-bar"><span class="ord-admin-brand">{site_title}</span>{noindex}<a href="{edit}">{ADMIN_EDIT_ICON}Edit entry</a><a href="{customizer}">Customizer</a><a href="{settings}">Site settings</a><span class="ord-admin-spacer"></span><a href="{site_url}" target="_blank" rel="noopener noreferrer">Open website</a></div><div id="ord-admin-spacer" aria-hidden="true"></div>"#
    ))
}

// Keep the pencil small and unfilled even when the stylesheet is unavailable.
const ADMIN_EDIT_ICON: &str = r#"<svg width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" viewBox="0 0 24 24" aria-hidden="true"><path d="m16 3 5 5-12 12-6 1 1-6Z"/><path d="m14 5 5 5"/></svg>"#;
const ADMIN_BAR_CSS: &str = r#"<link rel="stylesheet" href="/assets/admin-bar.css">"#;

fn inject_admin_bar(page: &str, bar: &str) -> String {
    if let Some(index) = page.find("<body") {
        let next = page.as_bytes().get(index + 5).copied().unwrap_or_default();
        if matches!(next, b'>' | b' ' | b'\t' | b'\n' | b'\r')
            && let Some(end) = page[index..].find('>')
        {
            let at = index + end + 1;
            // Load styles with the theme, before the first paint. Fragments
            // without a head keep their stylesheet immediately before the bar.
            let css = page[..at].rfind("</head>").unwrap_or(at);
            return format!(
                "{}{ADMIN_BAR_CSS}{}{bar}{}",
                &page[..css],
                &page[css..at],
                &page[at..]
            );
        }
    }
    format!("{ADMIN_BAR_CSS}{bar}{page}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    #[test]
    fn search_terms_are_decoded_normalized_and_bounded() {
        let parse = |s: &str| search_query(&s.parse().unwrap());
        assert_eq!(parse("/?q=++Caf%C3%A9+%26++Co+").unwrap(), "Café & Co");
        assert_eq!(parse("/?q=++").unwrap(), "");
        assert!(parse("/?q=a&q=b").is_err());
        assert!(parse(&format!("/?q={}", "x".repeat(121))).is_err());
        assert!(parse(&format!("/?q={}", "a+".repeat(13))).is_err());
    }

    #[test]
    fn requested_sort_only_accepts_az_and_za() {
        for (url, expected) in [
            ("/bedrijven", None),
            ("/bedrijven?sort=az", Some("az")),
            ("/bedrijven?sort=za", Some("za")),
            ("/bedrijven?sort=name", None),
            ("/bedrijven?sort=", None),
            ("/bedrijven?sort=ASC", None),
            ("/bedrijven?page=2&sort=za", Some("za")),
            ("/bedrijven?sort=az&sort=za", Some("az")),
        ] {
            assert_eq!(requested_sort(&url.parse().unwrap()), expected, "{url}");
        }
    }

    #[test]
    fn pagination_validates_pages_and_keeps_preview_paths_and_query_parameters() {
        for (url, expected) in [
            ("/stad/haven", Ok(1)),
            ("/stad/haven?page=2", Ok(2)),
            ("/stad/haven?q=x&page=15", Ok(15)),
            ("/stad/haven?page=0", Err(())),
            ("/stad/haven?page=-1", Err(())),
            ("/stad/haven?page=invalid", Err(())),
            ("/stad/haven?page=4294967296", Err(())),
            ("/stad/haven?page=1&page=2", Err(())),
        ] {
            assert_eq!(requested_page(&url.parse().unwrap()), expected, "{url}");
        }
        let uri: Uri = "/sites/7/stad/haven?q=a%26b&page=2".parse().unwrap();
        assert_eq!(page_url(&uri, 1), "/sites/7/stad/haven?q=a%26b");
        assert_eq!(page_url(&uri, 3), "/sites/7/stad/haven?q=a%26b&page=3");
        let vars = pagination_values(&uri, 2, 31, 15);
        assert_eq!(vars["pagination_pages"], "3");
        assert_eq!(
            vars["pagination_previous_url"],
            "/sites/7/stad/haven?q=a%26b"
        );
        assert_eq!(
            vars["pagination_next_url"],
            "/sites/7/stad/haven?q=a%26b&amp;page=3"
        );
        assert!(vars["pagination_links"].contains(r#"aria-current="page">2</span>"#));
        let empty = pagination_values(&uri, 1, 0, 15);
        assert_eq!(empty["results_empty"], "true");
        assert_eq!(empty["pagination"], "false");
        let large = pagination_values(&uri, 500, 15_000, 15);
        assert!(large["pagination_links"].len() < 1500);
        assert!(large["pagination_links"].contains("&hellip;"));
        assert_eq!(
            pagination_values(&uri, 3, 31, 15)["pagination_next_url"],
            ""
        );
    }

    #[test]
    fn daily_rotation_changes_at_local_midnight_even_on_a_short_day() {
        let day = |iso: &str| {
            let time = chrono::DateTime::parse_from_rfc3339(iso).unwrap();
            local_day("Europe/Amsterdam", time.into())
        };
        let first = day("2026-03-28T23:00:00Z");
        assert_eq!(first, day("2026-03-29T21:59:59Z"));
        assert_eq!(first + 1, day("2026-03-29T22:00:00Z"));
    }

    #[tokio::test]
    #[ignore = "requires a dedicated MySQL database in TEST_DATABASE_URL"]
    async fn mysql_server_side_collection_pagination() {
        async fn get(app: &Router, uri: &str) -> (StatusCode, String) {
            let response = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let body = to_bytes(response.into_body(), 2_000_000).await.unwrap();
            (status, String::from_utf8(body.to_vec()).unwrap())
        }

        fn titles(body: &str) -> Vec<String> {
            scraper::Html::parse_document(body)
                .select(&scraper::Selector::parse("#results-list > a h3").unwrap())
                .map(|card| card.text().collect())
                .collect()
        }

        let pool = MySqlPool::connect(
            &std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required"),
        )
        .await
        .unwrap();
        super::super::initialize(&pool).await.unwrap();
        let token = &super::super::new_token()[..16];
        let user = sqlx::query(&crate::db::sql(
            "INSERT INTO users (email, username, password_hash, registered_at) VALUES (?, ?, 'unused', UTC_TIMESTAMP())",
        )).bind(format!("{token}@example.com")).bind(token)
            .execute(&pool).await.unwrap().last_insert_id();
        let mut sites = Vec::new();
        for number in 0..2 {
            let site = sqlx::query(&crate::db::sql(
                "INSERT INTO workspaces (owner_id, domain, site_title, timezone, site_language, theme, created_at) VALUES (?, ?, 'Pagination test', 'UTC', 'nl', 'almeredirect', UTC_TIMESTAMP())",
            )).bind(user).bind(format!("pagination-{token}-{number}.example.com"))
                .execute(&pool).await.unwrap().last_insert_id();
            let mut collections = HashMap::new();
            for (slug, pattern) in [
                ("pages", "/pagina/{slug}"),
                ("city", "/stad/{slug}"),
                ("companies", "/bedrijf/{slug}"),
                ("categories", "/categorie/{slug}"),
            ] {
                let id = sqlx::query(&crate::db::sql(
                    "INSERT INTO content_types (workspace_id, name, slug, description, permalink_pattern, created_at) VALUES (?, ?, ?, '', ?, UTC_TIMESTAMP())",
                )).bind(site).bind(slug).bind(slug).bind(pattern)
                    .execute(&pool).await.unwrap().last_insert_id();
                collections.insert(slug, id);
            }
            sites.push((site, collections));
        }
        for district in ["Haven", "Buiten", "Hout"] {
            sqlx::query(&crate::db::sql(
                "INSERT INTO content_entries (content_type_id, title, slug, status, data, created_at, updated_at) VALUES (?, ?, ?, 'published', '{}', UTC_TIMESTAMP(), UTC_TIMESTAMP())",
            )).bind(sites[0].1["city"]).bind(format!("Almere {district}"))
                .bind(format!("almere-{}", district.to_lowercase()))
                .execute(&pool).await.unwrap();
        }
        let category_id = sqlx::query(&crate::db::sql(
            "INSERT INTO content_entries (content_type_id, title, slug, status, data, created_at, updated_at) VALUES (?, 'Winkelen', 'winkelen', 'published', '{}', UTC_TIMESTAMP(), UTC_TIMESTAMP())",
        )).bind(sites[0].1["categories"]).execute(&pool).await.unwrap().last_insert_id();
        // A category with no related companies must stay out of `nonempty` loops.
        sqlx::query(&crate::db::sql(
            "INSERT INTO content_entries (content_type_id, title, slug, status, data, created_at, updated_at) VALUES (?, 'Leegstand', 'leegstand', 'published', '{}', UTC_TIMESTAMP(), UTC_TIMESTAMP())",
        )).bind(sites[0].1["categories"]).execute(&pool).await.unwrap();
        for (site, district, count, status) in [
            (0, "Haven", 31, "published"),
            (0, "Buiten", 55, "published"),
            (0, "Haven", 1, "draft"),
            (1, "Haven", 1, "published"),
        ] {
            for number in 0..count {
                let title = format!("{district} {number:02} {status} site{site}");
                sqlx::query(&crate::db::sql(
                    "INSERT INTO content_entries (content_type_id, title, slug, status, data, created_at, updated_at) VALUES (?, ?, ?, ?, ?, UTC_TIMESTAMP(), UTC_TIMESTAMP())",
                )).bind(sites[site].1["companies"]).bind(&title).bind(slugify(&title))
                    .bind(status).bind(serde_json::json!({"stadsdeel": format!(" almere {district} ")}).to_string())
                    .execute(&pool).await.unwrap();
            }
        }
        // Only the 31 published Haven entries belong on this category page.
        sqlx::query(&crate::db::sql(
            "INSERT INTO content_entry_relations (entry_id, target_id)
             SELECT id, ? FROM content_entries WHERE content_type_id = ? AND title LIKE 'Haven %'",
        ))
        .bind(category_id)
        .bind(sites[0].1["companies"])
        .execute(&pool)
        .await
        .unwrap();
        let homepage = sqlx::query(&crate::db::sql(
            "INSERT INTO content_entries (content_type_id, title, slug, status, data, created_at, updated_at) VALUES (?, 'Home', 'home', 'published', '{}', UTC_TIMESTAMP(), UTC_TIMESTAMP())",
        )).bind(sites[0].1["pages"]).execute(&pool).await.unwrap().last_insert_id();
        sqlx::query(&crate::db::sql(
            "UPDATE workspaces SET homepage_entry_id = ? WHERE id = ?",
        ))
        .bind(homepage)
        .bind(sites[0].0)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(&crate::db::sql(
            "UPDATE content_entries SET data = ? WHERE content_type_id = ? AND title = 'Haven 00 published site0'",
        )).bind(serde_json::json!({"stadsdeel":"Almere Haven","categorie":"Cafés","adres":"Marktstraat","beschrijving":"Koffie & thee","email":"hidden@example.org"}).to_string())
            .bind(sites[0].1["companies"]).execute(&pool).await.unwrap();
        let app = super::super::router(pool, false).await.unwrap();
        let home = format!("/sites/{}", sites[0].0);
        let (status, page) = get(&app, &format!("{home}?q=++")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains(r#"id="home-search""#));
        assert_eq!(
            page.matches(&format!(r#"method="get" action="{home}""#))
                .count(),
            2
        );
        let (status, hits) = get(&app, &format!("{home}?q=caFE+markt+koffie+haven")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(titles(&hits), ["Haven 00 published site0"]);
        assert!(hits.contains(&format!(
            r#"href="{home}/bedrijf/haven-00-published-site0""#
        )));
        assert!(hits.contains(r#"value="caFE markt koffie haven""#));
        assert!(!hits.contains("Uitgelichte bedrijven"));
        let (status, json) = get(&app, &format!("{home}?q=caFE+markt&ord_suggest=1")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&json).unwrap(),
            serde_json::json!([{"title":"Haven 00 published site0","url":format!("{home}/bedrijf/haven-00-published-site0")}])
        );
        let (_, json) = get(&app, &format!("{home}?q=haven&ord_suggest=1")).await;
        let suggestions: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
        assert_eq!(suggestions.len(), 5);
        assert_eq!(suggestions[0]["title"], "Haven 00 published site0");
        for term in ["a", "site1", "draft", "hidden", "%25%25", "absent"] {
            let (status, json) = get(&app, &format!("{home}?ord_suggest=1&q={term}")).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(json, "[]");
        }
        let (status, hits) = get(&app, &format!("{home}?q=haven")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(hits.contains("Gevonden bedrijven (31)"));
        assert!(hits.contains(&format!(r#"href="{home}?q=haven&amp;page=2""#)));
        let (_, hits) = get(&app, &format!("{home}?q=buiten&page=4")).await;
        assert_eq!(titles(&hits).len(), 10);
        for term in ["%25", "_", "hidden", "draft", "site1", "%22%3E%3Cscript%3E"] {
            let (status, empty) = get(&app, &format!("{home}?q={term}")).await;
            assert_eq!(status, StatusCode::OK);
            assert!(empty.contains("Geen bedrijven gevonden"), "{term}");
            assert!(titles(&empty).is_empty());
            assert!(!empty.contains(r#"value=""><script>"#));
        }
        let base = format!("/sites/{}/stad", sites[0].0);
        let (status, first) = get(&app, &format!("{base}/almere-haven")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(titles(&first).len(), 15);
        assert!(
            titles(&first)
                .iter()
                .all(|title| title.contains("Haven") && title.ends_with("published site0"))
        );
        assert!(!first.contains("results-empty"));
        assert!(!first.contains("results.js"));
        assert!(first.contains(&format!("href=\"{base}/almere-haven?page=2\"")));
        // `nonempty` keeps only categories with related companies; the header
        // dropdown intentionally still lists every category.
        let filters: Vec<String> = scraper::Html::parse_document(&first)
            .select(&scraper::Selector::parse(".aside-filters a.menu-item").unwrap())
            .map(|link| link.text().collect())
            .collect();
        assert_eq!(filters, ["Winkelen"]);
        let (status, second) = get(&app, &format!("{base}/almere-haven?page=2")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(titles(&second).len(), 15);
        assert!(
            titles(&second)
                .iter()
                .all(|title| !titles(&first).contains(title))
        );
        assert!(second.contains(r#"aria-current="page">2</span>"#));
        let (status, domain_page) = get(
            &app,
            &format!("http://pagination-{token}-0.example.com/stad/almere-haven?page=2"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(titles(&domain_page), titles(&second));
        assert!(domain_page.contains(r#"href="/stad/almere-haven?page=3""#));
        let (status, category) = get(
            &app,
            &format!("/sites/{}/categorie/winkelen?page=2", sites[0].0),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(titles(&category).len(), 15);
        assert!(
            titles(&category)
                .iter()
                .all(|title| title.starts_with("Haven "))
        );
        let (_, last) = get(&app, &format!("{home}/categorie/winkelen?page=3&sort=az")).await;
        assert_eq!(titles(&last), ["Haven 30 published site0"]);
        assert_eq!(
            get(&app, &format!("{home}/categorie/winkelen?page=4"))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert!(category.contains(r#"aria-current="page">2</span>"#));
        let (status, third) = get(&app, &format!("{base}/almere-haven?page=3")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(titles(&third), ["Haven 00 published site0"]);
        let (status, beyond_fifty) = get(&app, &format!("{base}/almere-buiten?page=4")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(titles(&beyond_fifty).len(), 10);
        let (status, empty) = get(&app, &format!("{base}/almere-hout")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(titles(&empty).is_empty());
        assert!(empty.contains("Nog geen bedrijven in Almere Hout."));
        assert!(!empty.contains("id=\"results-pagination\""));
        assert_eq!(
            get(&app, &format!("{base}/almere-haven?page=4")).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get(&app, &format!("{base}/almere-haven?page=0")).await.0,
            StatusCode::BAD_REQUEST
        );
        // `same:stadsdeel` on a company page lists other companies from the
        // same district — never the entry itself or other districts.
        let (status, company) =
            get(&app, &format!("{home}/bedrijf/haven-00-published-site0")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(company.contains("Aanbevolen in Almere Haven"));
        let related: Vec<String> = scraper::Html::parse_document(&company)
            .select(&scraper::Selector::parse(".ad-comp-slider a[data-entry]").unwrap())
            .filter_map(|card| card.value().attr("data-entry").map(str::to_owned))
            .collect();
        assert_eq!(related.len(), 6);
        assert!(related.iter().all(|slug| slug.starts_with("haven-")));
        assert!(
            !related
                .iter()
                .any(|slug| slug == "haven-00-published-site0")
        );
        let (status, buiten) =
            get(&app, &format!("{home}/bedrijf/buiten-00-published-site0")).await;
        assert_eq!(status, StatusCode::OK);
        let related: Vec<String> = scraper::Html::parse_document(&buiten)
            .select(&scraper::Selector::parse(".ad-comp-slider a[data-entry]").unwrap())
            .filter_map(|card| card.value().attr("data-entry").map(str::to_owned))
            .collect();
        assert_eq!(related.len(), 6);
        assert!(related.iter().all(|slug| slug.starts_with("buiten-")));
    }

    #[test]
    fn validates_patterns_and_slug_generation() {
        for pattern in ["/blog/{slug}", "/news/updates/{slug}", "/{slug}"] {
            assert!(valid_pattern(pattern));
        }
        for pattern in [
            "https://example.com/{slug}",
            "//blog/{slug}",
            "/blog/{slug}/",
            "/blog/{slug}/{slug}",
            "/../{slug}",
            "/blog?x=1/{slug}",
            "/blog/%2e%2e/{slug}",
            "/Blog/{slug}",
            "/login/{slug}",
            "/auth/posts/{slug}",
            "/ord-manage/{slug}",
            "/sites/{slug}",
        ] {
            assert!(!valid_pattern(pattern), "{pattern}");
        }
        assert_eq!(slugify("My First Post!"), "my-first-post");
        assert_eq!(slugify("  2026: Updates & news  "), "2026-updates-news");
        assert_eq!(slugify("中文"), "entry");
        assert!(valid_slug(&slugify(&"x".repeat(200))));
        for slug in [
            "",
            "../file",
            "two--hyphens",
            "UPPER",
            "two/parts",
            "-leading",
            "trailing-",
            "é",
        ] {
            assert!(!valid_slug(slug));
        }
        assert_eq!(
            preview_path(4, "/blog/{slug}", "first-post", false),
            Some("/sites/4/blog/first-post".into())
        );
    }

    #[test]
    fn admin_bar_loads_styles_in_the_head_and_keeps_body_attributes() {
        let page =
            r#"<!doctype html><html><head></head><body class="dark"><h1>Hi</h1></body></html>"#;
        assert_eq!(
            inject_admin_bar(page, "BAR"),
            format!(
                r#"<!doctype html><html><head>{ADMIN_BAR_CSS}</head><body class="dark">BAR<h1>Hi</h1></body></html>"#
            )
        );
        assert_eq!(
            inject_admin_bar("<body>x</body>", "BAR"),
            format!("<body>{ADMIN_BAR_CSS}BARx</body>")
        );
        for fragment in ["<p>no body</p>", "<bodyguard>x</bodyguard>"] {
            assert_eq!(
                inject_admin_bar(fragment, "BAR"),
                format!("{ADMIN_BAR_CSS}BAR{fragment}")
            );
        }
    }

    #[test]
    fn admin_bar_pencil_has_intrinsic_size_and_no_fill_without_css() {
        let html = scraper::Html::parse_fragment(ADMIN_EDIT_ICON);
        let svg = html
            .select(&scraper::Selector::parse("svg").unwrap())
            .next()
            .unwrap();
        assert_eq!(svg.attr("width"), Some("14"));
        assert_eq!(svg.attr("height"), Some("14"));
        assert_eq!(svg.attr("fill"), Some("none"));
        assert_eq!(svg.attr("stroke"), Some("currentColor"));
    }

    #[test]
    fn uses_only_the_request_host_for_domain_routing() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "Example.com:18765".parse().unwrap());
        headers.insert("x-forwarded-host", "other.example.com".parse().unwrap());
        assert_eq!(
            host(&headers, &"/blog/post".parse().unwrap()),
            Some("example.com".into())
        );
        headers.insert(header::HOST, "user@example.com".parse().unwrap());
        assert!(host(&headers, &"/blog/post".parse().unwrap()).is_none());
    }
}
