use super::{AppState, User, permalinks, web, workspaces};
use axum::{
    Form, Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use sqlx::{MySqlPool, Row};
use std::collections::HashMap;

const KINDS: &[(&str, &str)] = &[
    ("text", "Text"),
    ("long_text", "Long text"),
    ("number", "Number"),
    ("date", "Date"),
    ("boolean", "Checkbox"),
    ("url", "URL"),
];
type Values = HashMap<String, String>;
type PageResult = Result<Response, Response>;

pub(super) async fn initialize(pool: &MySqlPool) -> Result<(), sqlx::Error> {
    for statement in [
        "CREATE TABLE IF NOT EXISTS content_types (
            id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
            workspace_id BIGINT UNSIGNED NOT NULL,
            name VARCHAR(100) CHARACTER SET utf8mb4 NOT NULL,
            slug VARCHAR(64) CHARACTER SET ascii NOT NULL,
            description TEXT CHARACTER SET utf8mb4 NOT NULL,
            created_at DATETIME NOT NULL,
            UNIQUE KEY workspace_slug (workspace_id, slug),
            FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
        ) ENGINE=InnoDB",
        "CREATE TABLE IF NOT EXISTS content_fields (
            id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
            content_type_id BIGINT UNSIGNED NOT NULL,
            label VARCHAR(100) CHARACTER SET utf8mb4 NOT NULL,
            field_key VARCHAR(64) CHARACTER SET ascii NOT NULL,
            kind VARCHAR(16) CHARACTER SET ascii NOT NULL,
            is_required BOOLEAN NOT NULL,
            UNIQUE KEY type_field (content_type_id, field_key),
            FOREIGN KEY (content_type_id) REFERENCES content_types(id) ON DELETE CASCADE
        ) ENGINE=InnoDB",
        "CREATE TABLE IF NOT EXISTS content_entries (
            id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
            content_type_id BIGINT UNSIGNED NOT NULL,
            title VARCHAR(120) CHARACTER SET utf8mb4 NOT NULL,
            status VARCHAR(16) CHARACTER SET ascii NOT NULL,
            data JSON NOT NULL,
            created_at DATETIME NOT NULL,
            updated_at DATETIME NOT NULL,
            INDEX type_updated (content_type_id, updated_at),
            FOREIGN KEY (content_type_id) REFERENCES content_types(id) ON DELETE CASCADE
        ) ENGINE=InnoDB",
    ] {
        sqlx::query(statement).execute(pool).await?;
    }
    Ok(())
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/content-types", get(list))
        .route(
            "/content-types/new",
            get(new_collection).post(create_collection),
        )
        .route("/content-types/{id}", get(collection))
        .route("/content-types/{id}/fields", post(add_field))
        .route("/content-types/{id}/permalink", post(save_permalink))
        .route("/content-types/{id}/entries", get(entries))
        .route(
            "/content-types/{id}/entries/new",
            get(new_entry).post(create_entry),
        )
        .route(
            "/content-types/{id}/entries/{entry_id}/edit",
            get(edit_entry).post(update_entry),
        )
        .route(
            "/content-types/{id}/entries/{entry_id}/delete",
            get(confirm_delete_entry).post(delete_entry),
        )
        .layer(DefaultBodyLimit::max(262144))
}

pub(super) async fn navigation(
    pool: &MySqlPool,
    workspace_id: u64,
) -> Result<Vec<(u64, String)>, sqlx::Error> {
    Ok(
        sqlx::query("SELECT id, name FROM content_types WHERE workspace_id = ? ORDER BY name, id")
            .bind(workspace_id)
            .fetch_all(pool)
            .await?
            .into_iter()
            .map(|row| (row.get("id"), row.get("name")))
            .collect(),
    )
}

struct Context {
    user: User,
    workspace_id: u64,
}

async fn context(state: &AppState, headers: &HeaderMap) -> Result<Context, Response> {
    let user = match super::me(State(state.clone()), headers.clone()).await {
        Ok(Json(user)) => user,
        Err(error) if error.0 == StatusCode::UNAUTHORIZED => {
            return Err(web::redirect(headers, "/login"));
        }
        Err(_) => return Err(StatusCode::INTERNAL_SERVER_ERROR.into_response()),
    };
    let site = workspaces::current_workspace(state, user.id)
        .await
        .ok_or_else(|| web::redirect(headers, "/workspaces"))?;
    Ok(Context {
        user,
        workspace_id: site.id,
    })
}

fn database<T>(result: Result<T, sqlx::Error>) -> Result<T, Response> {
    result.map_err(|error| {
        if error
            .as_database_error()
            .is_some_and(|error| error.is_unique_violation())
        {
            failure(
                StatusCode::CONFLICT,
                "That collection slug or field key already exists.",
            )
        } else {
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not save or load your content. Please try again.",
            )
        }
    })
}

fn failure(status: StatusCode, message: &str) -> Response {
    (status, Html(web::document("Content types", "workspace-page", &format!(
        r#"<main><section class="card w-full"><h1>Content types</h1><p class="message error" role="alert">{}</p><p><a href="/content-types">Back to content types</a></p></section></main>"#, web::escape(message)
    )))).into_response()
}

fn value<'a>(values: &'a Values, key: &str) -> &'a str {
    values.get(key).map(String::as_str).unwrap_or_default()
}

fn verify(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &Context,
    values: &Values,
) -> Result<(), Response> {
    if !web::valid_csrf(headers, value(values, "csrf"), state.secure_cookies) {
        return Err(failure(
            StatusCode::FORBIDDEN,
            "This form expired. Refresh and try again.",
        ));
    }
    if value(values, "workspace_id").parse::<u64>().ok() != Some(ctx.workspace_id) {
        return Err(failure(
            StatusCode::CONFLICT,
            "Your active workspace changed. Reopen the form in the correct workspace.",
        ));
    }
    Ok(())
}

fn hidden(state: &AppState, headers: &HeaderMap, ctx: &Context) -> String {
    let token = web::csrf_token(headers, state.secure_cookies);
    format!(
        r#"<input type="hidden" name="csrf" value="{token}"><input type="hidden" name="workspace_id" value="{}">"#,
        ctx.workspace_id
    )
}

async fn page(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &Context,
    title: &str,
    body: &str,
    selected: Option<u64>,
    status: StatusCode,
) -> Response {
    let token = web::csrf_token(headers, state.secure_cookies);
    let content =
        web::workspace_content_for_collection(state, &ctx.user, &token, title, title, body, selected)
            .await;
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

fn valid_key(input: &str, separator: u8) -> bool {
    !input.is_empty()
        && input.len() <= 64
        && input.as_bytes()[0].is_ascii_lowercase()
        && input
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == separator)
}

fn valid_label(input: &str, max: usize) -> bool {
    !input.is_empty() && input.chars().count() <= max && !input.chars().any(char::is_control)
}

fn collection_form(values: &Values, hidden: &str, error: Option<&str>) -> String {
    let name = web::escape(value(values, "name"));
    let slug = web::escape(value(values, "slug"));
    let description = web::escape(value(values, "description"));
    let pattern = web::escape(value(values, "permalink_pattern"));
    let error = error
        .map(|error| {
            format!(
                r#"<p class="message error" role="alert">{}</p>"#,
                web::escape(error)
            )
        })
        .unwrap_or_default();
    format!(
        r#"<section class="card w-full"><p class="eyebrow">CONTENT TYPES</p><h1>Add collection</h1><p class="intro">Create a collection such as Blog posts or Products. Define its fields next. It will appear in this workspace’s sidebar.</p>{error}<form method="post" action="/content-types/new">{hidden}<label for="collection-name">Collection name</label><input id="collection-name" name="name" value="{name}" maxlength="100" placeholder="Blog posts" required><label for="collection-slug">Slug</label><input id="collection-slug" name="slug" value="{slug}" maxlength="64" pattern="[a-z][a-z0-9-]*" placeholder="blog-posts" required><p class="field-hint">Lowercase letters, numbers, and hyphens. Start with a letter.</p><label for="collection-permalink">Permalink pattern (optional)</label><input id="collection-permalink" name="permalink_pattern" value="{pattern}" maxlength="180" placeholder="/blog/{{slug}}"><p class="field-hint">Use a path ending in {{slug}}, such as /blog/{{slug}}. Leave empty to keep public pages disabled. Published entries become public when a pattern is enabled.</p><label for="collection-description">Description</label><textarea class="content-textarea" id="collection-description" name="description" maxlength="1000" rows="3">{description}</textarea><button class="primary" type="submit">Create collection</button></form><p class="alternate"><a href="/content-types">Back to content types</a></p></section>"#
    )
}

async fn new_collection(State(state): State<AppState>, headers: HeaderMap) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let body = collection_form(&Values::new(), &hidden(&state, &headers, &ctx), None);
    Ok(page(
        &state,
        &headers,
        &ctx,
        "Content types",
        &body,
        None,
        StatusCode::OK,
    )
    .await)
}

async fn create_collection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let name = value(&values, "name").trim();
    let slug = value(&values, "slug").trim();
    let description = value(&values, "description").trim();
    let pattern = value(&values, "permalink_pattern").trim();
    let error = if !valid_label(name, 100) {
        Some("Collection name must contain 1–100 characters without control characters.")
    } else if !valid_key(slug, b'-') {
        Some("Use a slug of 1–64 lowercase letters, numbers, or hyphens, starting with a letter.")
    } else if !pattern.is_empty() && !permalinks::valid_pattern(pattern) {
        Some(
            "Use a permalink such as /blog/{slug}, with lowercase path segments and a final {slug}. Admin routes are reserved.",
        )
    } else if description.chars().count() > 1000 {
        Some("Description must be 1,000 characters or fewer.")
    } else {
        None
    };
    if let Some(error) = error {
        let body = collection_form(&values, &hidden(&state, &headers, &ctx), Some(error));
        return Ok(page(
            &state,
            &headers,
            &ctx,
            "Content types",
            &body,
            None,
            StatusCode::BAD_REQUEST,
        )
        .await);
    }
    let result = sqlx::query("INSERT INTO content_types (workspace_id, name, slug, description, permalink_pattern, created_at) VALUES (?, ?, ?, ?, ?, UTC_TIMESTAMP())")
        .bind(ctx.workspace_id).bind(name).bind(slug).bind(description).bind((!pattern.is_empty()).then_some(pattern)).execute(&state.pool).await;
    match result {
        Ok(result) => Ok(web::redirect(
            &headers,
            &format!("/content-types/{}", result.last_insert_id()),
        )),
        Err(error)
            if error
                .as_database_error()
                .is_some_and(|error| error.is_unique_violation()) =>
        {
            let body = collection_form(
                &values,
                &hidden(&state, &headers, &ctx),
                Some(
                    "This workspace already has a collection with that slug or permalink pattern.",
                ),
            );
            Ok(page(
                &state,
                &headers,
                &ctx,
                "Content types",
                &body,
                None,
                StatusCode::CONFLICT,
            )
            .await)
        }
        Err(_) => Err(failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not create the collection. Please try again.",
        )),
    }
}

struct Collection {
    id: u64,
    workspace_id: u64,
    permalink_pattern: Option<String>,
    name: String,
    slug: String,
    description: String,
    theme: Option<String>,
}

async fn load_collection(
    pool: &MySqlPool,
    workspace_id: u64,
    id: u64,
) -> Result<Collection, Response> {
    let row = database(sqlx::query("SELECT id, name, slug, description, permalink_pattern, theme FROM content_types WHERE id = ? AND workspace_id = ?")
        .bind(id).bind(workspace_id).fetch_optional(pool).await)?
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Collection not found in the active workspace."))?;
    Ok(Collection {
        id: row.get("id"),
        workspace_id,
        permalink_pattern: row.get("permalink_pattern"),
        theme: row.get("theme"),
        name: row.get("name"),
        slug: row.get("slug"),
        description: row.get("description"),
    })
}

async fn list(State(state): State<AppState>, headers: HeaderMap) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let rows = database(sqlx::query("SELECT t.id, t.name, t.description, (SELECT COUNT(*) FROM content_entries e WHERE e.content_type_id = t.id) AS entry_count FROM content_types t WHERE t.workspace_id = ? ORDER BY t.name, t.id")
        .bind(ctx.workspace_id).fetch_all(&state.pool).await)?;
    let mut cards = String::new();
    for row in rows {
        let id: u64 = row.get("id");
        let name = web::escape(row.get::<&str, _>("name"));
        let description = web::escape(row.get::<&str, _>("description"));
        let count: i64 = row.get("entry_count");
        cards.push_str(&format!(r#"<section class="card"><h2 class="mb-2">{name}</h2><p class="content-description">{description}</p><p class="field-hint">{count} entries</p><div class="content-actions"><a class="site-action" href="/content-types/{id}/entries">Manage entries</a><a href="/content-types/{id}">Fields &amp; settings</a></div></section>"#));
    }
    if cards.is_empty() {
        cards = "<section class=\"card\"><h2>No collections yet</h2><p>Create a collection, define its fields, then start adding entries from the sidebar.</p></section>".into();
    }
    let body = format!(
        r#"<section class="dashboard"><div class="dashboard-heading"><div><p class="eyebrow">COLLECTION BUILDER</p><h1>Content types</h1><p class="intro">Collections and fields for this workspace.</p></div><a class="site-action" href="/content-types/new">+ Add collection</a></div><div class="grid gap-4">{cards}</div></section>"#
    );
    Ok(page(
        &state,
        &headers,
        &ctx,
        "Content types",
        &body,
        None,
        StatusCode::OK,
    )
    .await)
}

struct Field {
    label: String,
    key: String,
    kind: String,
    required: bool,
}

async fn fields<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::MySql>,
    id: u64,
) -> Result<Vec<Field>, Response> {
    Ok(database(sqlx::query("SELECT label, field_key, kind, is_required FROM content_fields WHERE content_type_id = ? ORDER BY id")
        .bind(id).fetch_all(executor).await)?.into_iter().map(|row| Field {
            label: row.get("label"), key: row.get("field_key"), kind: row.get("kind"), required: row.get::<i8, _>("is_required") != 0,
        }).collect())
}

async fn collection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let definitions = fields(&state.pool, id).await?;
    let name = web::escape(&item.name);
    let slug = web::escape(&item.slug);
    let description = web::escape(&item.description);
    let theme_options = super::themes::installed();
    let permalink_settings = permalink_form(&item, &hidden(&state, &headers, &ctx), &theme_options);
    let count: i64 = database(
        sqlx::query_scalar("SELECT COUNT(*) FROM content_entries WHERE content_type_id = ?")
            .bind(id)
            .fetch_one(&state.pool)
            .await,
    )?;
    let mut rows = String::new();
    for field in &definitions {
        let label = web::escape(&field.label);
        let key = web::escape(&field.key);
        let kind = KINDS
            .iter()
            .find(|(code, _)| *code == field.kind)
            .map_or("Unknown", |(_, label)| *label);
        let required = if field.required {
            "Required"
        } else {
            "Optional"
        };
        rows.push_str(&format!(r#"<li class="content-field-row"><strong>{label}</strong><code>{key}</code><span>{kind} · {required}</span></li>"#));
    }
    if rows.is_empty() {
        rows = "<li>No custom fields yet. Every entry already has a title and status.</li>".into();
    }
    let builder = if count == 0 && definitions.len() < 32 {
        let hidden = hidden(&state, &headers, &ctx);
        let options = KINDS
            .iter()
            .map(|(key, label)| format!(r#"<option value="{key}">{label}</option>"#))
            .collect::<String>();
        format!(
            r#"<section class="card mt-6"><h2>Add field</h2><form method="post" action="/content-types/{id}/fields">{hidden}<label for="field-label">Field label</label><input id="field-label" name="label" maxlength="100" placeholder="Summary" required><label for="field-key">Field key</label><input id="field-key" name="key" maxlength="64" pattern="[a-z][a-z0-9_]*" placeholder="summary" required><p class="field-hint">Lowercase letters, numbers, and underscores. Start with a letter.</p><label for="field-kind">Field type</label><select class="site-select" id="field-kind" name="kind">{options}</select><label class="content-checkbox"><input type="checkbox" name="required" value="true"> Required field</label><button class="primary" type="submit">Add field</button></form></section>"#
        )
    } else {
        "<p class=\"field-hint mt-6\">Field structure is locked after the first entry, or when the 32-field limit is reached. This keeps existing entries valid.</p>".into()
    };
    let body = format!(
        r#"<section class="w-full"><section class="card"><p class="eyebrow">COLLECTION</p><h1>{name}</h1><p class="content-description">{description}</p><p class="field-hint">Slug: {slug} · {count} entries</p><div class="content-actions"><a class="site-action" href="/content-types/{id}/entries">Manage entries</a><a href="/content-types/{id}/entries/new">+ Add entry</a></div><h2 class="mt-6">Fields</h2><ul class="content-fields">{rows}</ul><p class="field-hint mt-4">Define all fields before creating your first entry.</p></section>{permalink_settings}{builder}</section>"#
    );
    Ok(page(
        &state,
        &headers,
        &ctx,
        "Content types",
        &body,
        None,
        StatusCode::OK,
    )
    .await)
}

fn permalink_form(item: &Collection, hidden: &str, themes: &[(String, String)]) -> String {
    let id = item.id;
    let pattern = web::escape(item.permalink_pattern.as_deref().unwrap_or_default());
    let example = format!("/{}/{{slug}}", item.slug);
    let theme_select = if themes.is_empty() {
        String::new()
    } else {
        let options = themes
            .iter()
            .map(|(slug, name)| {
                format!(
                    r#"<option value="{}"{}>{}</option>"#,
                    web::escape(slug),
                    if item.theme.as_deref() == Some(slug.as_str()) {
                        " selected"
                    } else {
                        ""
                    },
                    web::escape(name)
                )
            })
            .collect::<String>();
        format!(
            r#"<label for="permalink-theme">Theme</label><select class="site-select" id="permalink-theme" name="theme"><option value="">Workspace theme</option>{options}</select><p class="field-hint">Choose a theme to render this collection’s public pages differently.</p>"#
        )
    };
    format!(
        r#"<section class="card mt-6"><h2>Permalinks</h2><form method="post" action="/content-types/{id}/permalink">{hidden}<label for="permalink-pattern">URL pattern</label><input id="permalink-pattern" name="permalink_pattern" value="{pattern}" maxlength="180" placeholder="{example}"><p class="field-hint">End with {{slug}}, for example {example}. Leave empty to disable public pages. Enabling this makes all Published entries in this collection public; Drafts remain private.</p>{theme_select}<p class="field-hint">Changing the pattern changes all entry URLs. Old URLs do not redirect. Domain URLs require a unique workspace domain pointing to this app; public preview links work without DNS changes.</p><button class="primary" type="submit">Save permalink pattern</button></form></section>"#
    )
}

async fn save_permalink(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    load_collection(&state.pool, ctx.workspace_id, id).await?;
    let pattern = value(&values, "permalink_pattern").trim();
    if !pattern.is_empty() && !permalinks::valid_pattern(pattern) {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Use a path such as /blog/{slug}, ending with {slug}. Use lowercase letters, numbers, and single hyphens in path segments. Admin routes are reserved.",
        ));
    }
    let theme = match value(&values, "theme") {
        "" => None,
        slug if super::themes::installed().iter().any(|(installed, _)| installed == slug) => {
            Some(slug.to_owned())
        }
        _ => {
            return Err(failure(StatusCode::BAD_REQUEST, "Choose a valid theme."));
        }
    };
    let result = sqlx::query(
        "UPDATE content_types SET permalink_pattern = ?, theme = ? WHERE id = ? AND workspace_id = ?",
    )
    .bind((!pattern.is_empty()).then_some(pattern))
    .bind(theme)
    .bind(id)
    .bind(ctx.workspace_id)
    .execute(&state.pool)
    .await;
    if let Err(error) = result {
        if error
            .as_database_error()
            .is_some_and(|error| error.is_unique_violation())
        {
            return Err(failure(
                StatusCode::CONFLICT,
                "Another collection in this workspace already uses that permalink pattern.",
            ));
        }
        return Err(failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save the permalink pattern.",
        ));
    }
    Ok(web::redirect(&headers, &format!("/content-types/{id}")))
}

async fn add_field(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    load_collection(&state.pool, ctx.workspace_id, id).await?;
    let label = value(&values, "label").trim();
    let key = value(&values, "key").trim();
    let kind = value(&values, "kind");
    if !valid_label(label, 100)
        || !valid_key(key, b'_')
        || !KINDS.iter().any(|(code, _)| *code == kind)
        || !matches!(value(&values, "required"), "" | "true")
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Provide a valid field label, key, and supported field type.",
        ));
    }
    let mut tx = database(state.pool.begin().await)?;
    database(
        sqlx::query("SELECT id FROM content_types WHERE id = ? AND workspace_id = ? FOR UPDATE")
            .bind(id)
            .bind(ctx.workspace_id)
            .fetch_one(&mut *tx)
            .await,
    )?;
    let entries: i64 = database(
        sqlx::query_scalar("SELECT COUNT(*) FROM content_entries WHERE content_type_id = ?")
            .bind(id)
            .fetch_one(&mut *tx)
            .await,
    )?;
    let count: i64 = database(
        sqlx::query_scalar("SELECT COUNT(*) FROM content_fields WHERE content_type_id = ?")
            .bind(id)
            .fetch_one(&mut *tx)
            .await,
    )?;
    if entries != 0 || count >= 32 {
        return Err(failure(
            StatusCode::CONFLICT,
            "Fields are locked after the first entry, or at the 32-field limit.",
        ));
    }
    database(sqlx::query("INSERT INTO content_fields (content_type_id, label, field_key, kind, is_required) VALUES (?, ?, ?, ?, ?)")
        .bind(id).bind(label).bind(key).bind(kind).bind(value(&values, "required") == "true").execute(&mut *tx).await)?;
    database(tx.commit().await)?;
    Ok(web::redirect(&headers, &format!("/content-types/{id}")))
}

async fn entries(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(flags): Query<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let rows = database(sqlx::query("SELECT e.id, e.title, e.status, e.slug, DATE_FORMAT(e.updated_at, '%Y-%m-%d %H:%i:%s') AS updated, w.timezone, w.date_format, w.time_format FROM content_entries e JOIN content_types t ON t.id = e.content_type_id JOIN workspaces w ON w.id = t.workspace_id WHERE t.id = ? AND w.id = ? AND w.owner_id = ? ORDER BY e.updated_at DESC, e.id DESC")
        .bind(id).bind(ctx.workspace_id).bind(ctx.user.id).fetch_all(&state.pool).await)?;
    let mut cards = String::new();
    for row in rows {
        let entry_id: u64 = row.get("id");
        let title = web::escape(row.get::<&str, _>("title"));
        let status = web::escape(row.get::<&str, _>("status"));
        let timezone = row
            .get::<&str, _>("timezone")
            .parse::<chrono_tz::Tz>()
            .map_err(|_| {
                failure(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Could not format entry dates.",
                )
            })?;
        let updated = format_entry_date(
            row.get("updated"),
            timezone,
            row.get("date_format"),
            row.get("time_format"),
        )
        .ok_or_else(|| {
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not format entry dates.",
            )
        })?;
        let updated = web::escape(&updated);
        let permalink = item
            .permalink_pattern
            .as_deref()
            .zip(row.get::<Option<&str>, _>("slug"))
            .and_then(|(pattern, slug)| permalinks::entry_path(pattern, slug))
            .map(|path| {
                format!(
                    "<p class=\"mt-2 text-sm text-slate-500\"><code class=\"rounded bg-slate-50 px-2 py-1 [overflow-wrap:anywhere]\">{}</code></p>",
                    web::escape(&path)
                )
            })
            .unwrap_or_default();
        let (status_label, status_classes) = if status == "published" {
            ("Published", "bg-emerald-50 text-emerald-800")
        } else {
            ("Draft", "bg-slate-100 text-slate-600")
        };
        let preview = entry_list_preview(&item, &status, row.get("slug"));
        cards.push_str(&format!(
            r#"<section class="flex flex-col gap-5 rounded-xl border border-slate-200 bg-white p-5 shadow-sm transition-colors hover:border-brand/40 sm:flex-row sm:items-center sm:gap-6 sm:p-6">
<a class="flex min-w-0 flex-1 items-center gap-4 text-[var(--ink)] no-underline hover:text-brand" href="/content-types/{id}/entries/{entry_id}/edit">
<span class="hidden h-16 w-14 shrink-0 place-items-center rounded-xl bg-brand/10 text-brand sm:grid" aria-hidden="true"><svg class="size-7" viewBox="0 0 24 24"><path d="M14 3H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V9Z"/><path d="M14 3v6h6M8 13h8M8 17h5"/></svg></span>
<div class="min-w-0 flex-1"><h2 class="mb-2 text-[21px] leading-snug [overflow-wrap:anywhere]">{title}</h2>
<div class="flex flex-wrap items-center gap-x-4 gap-y-2"><span class="inline-flex items-center gap-1.5 rounded-full px-2.5 py-1 text-xs font-semibold {status_classes}" data-status="{status}"><span class="size-1.5 rounded-full bg-current" aria-hidden="true"></span>{status_label}</span>
<span class="inline-flex items-center gap-1.5 text-[13px] text-slate-500"><svg class="size-4 shrink-0" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/></svg>Updated {updated}</span></div>{permalink}</div></a>
<div class="flex shrink-0 flex-wrap items-center gap-2 sm:ml-auto">{preview}
<a class="inline-flex h-10 items-center gap-2 rounded-md bg-brand/10 px-3 text-sm font-semibold text-brand no-underline transition-colors hover:bg-brand/15 hover:text-brand-dark" href="/content-types/{id}/entries/{entry_id}/edit"><svg class="size-4" viewBox="0 0 24 24" aria-hidden="true"><path d="m16 3 5 5-12 12-6 1 1-6Z"/><path d="m14 5 5 5"/></svg>Edit</a>
<a class="inline-flex size-10 shrink-0 items-center justify-center rounded-md border border-red-100 text-red-700 transition-colors hover:bg-red-50 hover:text-red-800" href="/content-types/{id}/entries/{entry_id}/delete" aria-label="Delete entry: {title}" title="Delete entry"><svg class="size-5" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 6h18M9 6V3h6v3M5 6l1 15h12l1-15M10 10v7M14 10v7"/></svg></a></div></section>"#
        ));
    }
    if cards.is_empty() {
        cards = format!(
            r##"<section class="grid grid-cols-1 items-center gap-5 rounded-xl border border-slate-200 bg-white bg-[radial-gradient(ellipse_at_top_left,#eeedfd_0,transparent_65%)] px-6 py-8 text-center shadow-sm min-[651px]:grid-cols-[144px_minmax(0,1fr)] min-[651px]:gap-8 min-[651px]:p-10 min-[651px]:text-left" aria-labelledby="empty-entries-title">
<div class="mx-auto w-28 text-brand min-[651px]:w-36" aria-hidden="true"><svg class="block h-auto w-full" viewBox="0 0 140 140"><circle cx="70" cy="70" r="62" fill="#eeedfd" stroke="none"/><rect x="30" y="22" width="72" height="92" rx="10" fill="#f8f7ff" stroke="#c9c5ee" transform="rotate(-10 66 68)"/><rect x="35" y="17" width="72" height="92" rx="10" fill="white"/><path d="M51 41h40M51 53h29M51 69h40M51 81h23" stroke-linecap="round"/><circle cx="105" cy="105" r="20" fill="#5955da" stroke="none"/><path d="M105 96v18M96 105h18" stroke="white" stroke-width="2.5" stroke-linecap="round"/><path d="m19 35 2-6 2 6 6 2-6 2-2 6-2-6-6-2Z" fill="#c9c5ee" stroke="none"/><circle cx="117" cy="28" r="4" fill="#b7b1eb" stroke="none"/></svg></div>
<div class="min-w-0"><h2 class="mb-2 text-[clamp(23px,2.2vw,30px)] leading-tight tracking-tight" id="empty-entries-title">No entries yet. Plenty of possibilities.</h2>
<p class="mb-5 text-base leading-relaxed text-slate-500">A quick thought, a big idea, or something worth sharing. Give your collection its first entry.</p>
<a class="inline-flex items-center gap-2 rounded-md bg-brand px-4 py-3 text-base font-semibold text-white no-underline transition-colors hover:bg-brand-dark hover:text-white" href="/content-types/{id}/entries/new"><svg class="size-5" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>Add first entry</a>
<span class="mt-3 block text-[13px] text-slate-500">Start with a draft. Publish when you're ready.</span></div></section>"##
        );
    }
    let name = web::escape(&item.name);
    let message = if value(&flags, "deleted") == "1" {
        r#"<p class="mb-5 rounded-md border border-emerald-200 bg-emerald-50 px-4 py-3 text-base text-emerald-800" role="status">Entry deleted.</p>"#
    } else {
        ""
    };
    let body = format!(
        r#"<section class="w-full"><div class="mb-6 flex flex-col items-start justify-between gap-6 sm:flex-row"><div><p class="mb-2 text-xs font-bold tracking-[.12em] text-slate-500">COLLECTION ENTRIES</p><h1>{name}</h1><a class="text-sm font-semibold text-brand underline-offset-4 hover:underline" href="/content-types/{id}">Fields &amp; settings</a></div><a class="inline-flex shrink-0 items-center gap-2 rounded-md bg-brand px-4 py-3 text-sm font-semibold text-white no-underline transition-colors hover:bg-brand-dark hover:text-white" href="/content-types/{id}/entries/new"><svg class="size-4" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>Add entry</a></div>{message}<div class="grid gap-4">{cards}</div></section>"#
    );
    Ok(page(
        &state,
        &headers,
        &ctx,
        "Entries",
        &body,
        Some(id),
        StatusCode::OK,
    )
    .await)
}

fn entry_list_preview(item: &Collection, status: &str, slug: Option<&str>) -> String {
    if status != "published" {
        return String::new();
    }
    item.permalink_pattern
        .as_deref()
        .zip(slug)
        .and_then(|(pattern, slug)| permalinks::preview_path(item.workspace_id, pattern, slug))
        .map(|path| format!(
            r#"<a class="inline-flex h-10 items-center gap-2 rounded-md border border-slate-200 px-3 text-sm font-semibold text-brand no-underline transition-colors hover:bg-brand/5 hover:text-brand-dark" href="{}" target="_blank" rel="noopener noreferrer"><svg class="size-4" viewBox="0 0 24 24" aria-hidden="true"><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12Z"/><circle cx="12" cy="12" r="3"/></svg>Preview</a>"#,
            web::escape(&path)
        ))
        .unwrap_or_default()
}

fn valid_date(value: &str) -> bool {
    if value.len() != 10 || value.as_bytes()[4] != b'-' || value.as_bytes()[7] != b'-' {
        return false;
    }
    if !value
        .bytes()
        .enumerate()
        .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
    {
        return false;
    }
    let year = value[..4].parse::<u32>().unwrap_or(0);
    let month = value[5..7].parse::<u32>().unwrap_or(0);
    let day = value[8..].parse::<u32>().unwrap_or(0);
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days = match month {
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => 0,
    };
    year > 0 && day > 0 && day <= days
}

fn validate_entry(definitions: &[Field], values: &Values) -> Result<Values, String> {
    if !valid_label(value(values, "title").trim(), 120) {
        return Err("Entry title must contain 1–120 characters without control characters.".into());
    }
    if !matches!(value(values, "status"), "draft" | "published") {
        return Err("Choose Draft or Published.".into());
    }
    let slug = value(values, "slug").trim();
    if !slug.is_empty() && !permalinks::valid_slug(slug) {
        return Err("Entry slug must contain 1–120 lowercase letters or numbers, separated by single hyphens.".into());
    }
    if values.keys().any(|key| {
        !["csrf", "workspace_id", "title", "status", "slug"].contains(&key.as_str())
            && !definitions
                .iter()
                .any(|field| *key == format!("f_{}", field.key))
    }) {
        return Err("The form contains unknown fields. Reload the collection form.".into());
    }
    let mut data = Values::new();
    for field in definitions {
        let key = format!("f_{}", field.key);
        let input = value(values, &key);
        let input = if field.kind == "long_text" {
            input
        } else {
            input.trim()
        };
        let missing = if field.kind == "boolean" {
            input != "true"
        } else {
            input.trim().is_empty()
        };
        if field.required && missing {
            return Err(format!("{} is required.", field.label));
        }
        let valid = match field.kind.as_str() {
            "text" => input.chars().count() <= 500 && !input.chars().any(char::is_control),
            "long_text" => {
                input.chars().count() <= 10000
                    && !input
                        .chars()
                        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            }
            "number" => input.is_empty() || input.parse::<f64>().is_ok_and(f64::is_finite),
            "date" => input.is_empty() || valid_date(input),
            "boolean" => matches!(input, "" | "true"),
            "url" => {
                input.is_empty()
                    || (input.len() <= 2048
                        && input.parse::<axum::http::Uri>().is_ok_and(|uri| {
                            matches!(uri.scheme_str(), Some("http" | "https"))
                                && uri
                                    .authority()
                                    .is_some_and(|authority| !authority.host().is_empty())
                        }))
            }
            _ => false,
        };
        if !valid {
            return Err(format!(
                "{} has an invalid value or exceeds its length limit.",
                field.label
            ));
        }
        data.insert(
            field.key.clone(),
            if field.kind == "boolean" {
                (input == "true").to_string()
            } else {
                input.to_owned()
            },
        );
    }
    Ok(data)
}

#[derive(Clone, Copy)]
enum EntryFeedback<'a> {
    Saved,
    Error(&'a str),
}

fn entry_form(
    item: &Collection,
    definitions: &[Field],
    values: &Values,
    hidden: &str,
    entry_id: Option<u64>,
    feedback: Option<EntryFeedback<'_>>,
    links: &str,
) -> String {
    let error = match feedback {
        Some(EntryFeedback::Error(error)) => Some(error),
        _ => None,
    };
    let id = item.id;
    let name = web::escape(&item.name);
    let title = web::escape(value(values, "title"));
    let slug = web::escape(value(values, "slug"));
    let path = item
        .permalink_pattern
        .as_deref()
        .map(|pattern| {
            permalinks::entry_path(pattern, value(values, "slug"))
                .unwrap_or_else(|| pattern.to_owned())
        })
        .unwrap_or_else(|| "Not configured".into());
    let path = web::escape(&path);
    let path = if entry_id.is_some() && error.is_none() && value(values, "status") == "published" {
        item.permalink_pattern.as_deref().and_then(|pattern| permalinks::preview_path(item.workspace_id, pattern, value(values, "slug")))
            .map(|preview| format!(r#"<a class="entry-permalink-value" href="{preview}" target="_blank" rel="noopener noreferrer"><code>{path}</code></a>"#))
            .unwrap_or_else(|| format!(r#"<code class="entry-permalink-value">{path}</code>"#))
    } else {
        format!(r#"<code class="entry-permalink-value">{path}</code>"#)
    };
    let prefix = web::escape(
        item.permalink_pattern
            .as_deref()
            .and_then(|pattern| pattern.strip_suffix("{slug}"))
            .unwrap_or_default(),
    );
    let expanded = if error.is_some() { " open" } else { "" };
    let heading = if entry_id.is_some() {
        "Edit entry"
    } else {
        "Add entry"
    };
    let action = entry_id.map_or_else(
        || format!("/content-types/{id}/entries/new"),
        |entry| format!("/content-types/{id}/entries/{entry}/edit"),
    );
    let message = error
        .map(|error| {
            format!(
                r#"<p class="message error" role="alert">{}</p>"#,
                web::escape(error)
            )
        })
        .unwrap_or_else(|| {
            if matches!(feedback, Some(EntryFeedback::Saved)) {
                "<p class=\"message success\" role=\"status\">Entry saved.</p>".into()
            } else {
                String::new()
            }
        });
    let delete_link = entry_id.map(|entry_id| format!(r#"<a class="entry-delete" href="/content-types/{id}/entries/{entry_id}/delete">Delete entry</a>"#)).unwrap_or_default();
    let mut inputs = String::new();
    for field in definitions {
        let key = format!("f_{}", field.key);
        let input = web::escape(value(values, &key));
        let label = web::escape(&field.label);
        let required = if field.required { " required" } else { "" };
        let hint = if field.required {
            "Required"
        } else {
            "Optional"
        };
        inputs.push_str(&match field.kind.as_str() {
            "boolean" => format!(r#"<label class="content-checkbox" for="{key}"><input id="{key}" type="checkbox" name="{key}" value="true"{}{required}> {label} ({hint})</label>"#, if input == "true" { " checked" } else { "" }),
            "long_text" => format!(r#"<label for="{key}">{label} ({hint})</label><textarea class="content-textarea" id="{key}" name="{key}" maxlength="10000" rows="8"{required}>{input}</textarea>"#),
            kind => {
                let (kind, extra) = match kind { "number" => ("number", " step=\"any\""), "date" => ("date", " min=\"0001-01-01\" max=\"9999-12-31\""), "url" => ("url", " maxlength=\"2048\""), _ => ("text", " maxlength=\"500\"") };
                format!(r#"<label for="{key}">{label} ({hint})</label><input id="{key}" type="{kind}" name="{key}" value="{input}"{extra}{required}>"#)
            }
        });
    }
    let is_published = value(values, "status") == "published";
    let published = if is_published { " checked" } else { "" };
    let draft = if is_published { "" } else { " checked" };
    format!(
        r#"<section class="entry-editor w-full"><nav class="entry-breadcrumbs" aria-label="Breadcrumb"><ol><li><a href="/">Dashboard</a></li><li><a href="/content-types/{id}/entries">{name}</a></li><li aria-current="page">{heading}</li></ol></nav>{message}<form class="entry-editor-layout" method="post" action="{action}">{hidden}<div class="entry-editor-main"><section class="card"><p class="eyebrow">{name}</p><h1>{heading}</h1><label for="entry-title">Entry title</label><input id="entry-title" name="title" value="{title}" maxlength="120" required><div class="entry-permalink"><span class="field-hint">Permalink</span>{path}<details id="permalink-editor" class="entry-permalink-editor"{expanded}><summary aria-label="Edit permalink" title="Edit permalink"><svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path d="m16 3 5 5-12 12-6 1 1-6Z"/><path d="m14 5 5 5"/></svg></summary><label class="sr-only" for="entry-slug">Entry slug</label><div class="entry-permalink-input"><span>{prefix}</span><input id="entry-slug" name="slug" value="{slug}" maxlength="120" pattern="[a-z0-9]+(-[a-z0-9]+)*" placeholder="generated-from-title" title="Changing a saved slug changes its public URL."></div></details></div>{inputs}</section></div><aside class="entry-publish card" aria-labelledby="publishing-heading"><h2 id="publishing-heading">Publishing</h2><fieldset class="entry-status"><legend>Status</legend><div class="entry-status-options"><label class="entry-status-choice" data-status="draft"><input class="sr-only" type="radio" name="status" value="draft"{draft}><svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M8 12h8"/></svg><span>Draft</span></label><label class="entry-status-choice" data-status="published"><input class="sr-only" type="radio" name="status" value="published"{published}><svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="m8 12 3 3 5-6"/></svg><span>Published</span></label></div></fieldset><p class="field-hint">Published entries are public only when the collection has a permalink pattern enabled.</p><button class="primary" type="submit">Save</button>{links}{delete_link}</aside></form></section>"#
    )
}

fn permalink_links(item: &Collection, values: &Values, saved: bool) -> String {
    let Some(pattern) = item.permalink_pattern.as_deref() else {
        return format!(
            r#"<p class="field-hint w-full mt-4">Public pages are disabled. <a href="/content-types/{}">Set a collection permalink pattern</a> to enable them.</p>"#,
            item.id
        );
    };
    let links = if saved && value(values, "status") == "published" {
        permalinks::preview_path(item.workspace_id, pattern, value(values, "slug").trim())
            .map(|preview| format!(r#"<div class="content-actions"><a href="{preview}" target="_blank" rel="noopener noreferrer"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12Z"/><circle cx="12" cy="12" r="3"/></svg><span>Preview</span></a></div>"#))
            .unwrap_or_default()
    } else {
        "<p class=\"field-hint\">Save as Published to make this entry public. Draft URLs return 404.</p>".into()
    };
    format!(r#"<div class="entry-public-links">{links}</div>"#)
}

fn format_entry_date(
    timestamp: &str,
    timezone: chrono_tz::Tz,
    date_key: &str,
    time_key: &str,
) -> Option<String> {
    let date = workspaces::DATE_FORMATS
        .iter()
        .find(|(key, _, _)| *key == date_key)?
        .2;
    let time = workspaces::TIME_FORMATS
        .iter()
        .find(|(key, _, _)| *key == time_key)?
        .2;
    let timestamp = chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H:%M:%S").ok()?;
    Some(
        timestamp
            .and_utc()
            .with_timezone(&timezone)
            .format(&format!("{date} {time} %Z"))
            .to_string(),
    )
}

fn entry_metadata(timestamps: Option<(&str, &str)>) -> String {
    let (created, updated) = timestamps.unwrap_or(("Not saved yet", "Not saved yet"));
    let created = web::escape(created);
    let updated = web::escape(updated);
    format!(
        r#"<dl class="entry-metadata"><div><dt>Created</dt><dd>{created}</dd></div><div><dt>Last changed</dt><dd>{updated}</dd></div></dl>"#
    )
}

async fn entry_page(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &Context,
    item: &Collection,
    entry_id: Option<u64>,
    values: &Values,
    feedback: Option<EntryFeedback<'_>>,
) -> Response {
    let error = match feedback {
        Some(EntryFeedback::Error(error)) => Some(error),
        _ => None,
    };
    let definitions = match fields(&state.pool, item.id).await {
        Ok(fields) => fields,
        Err(response) => return response,
    };
    let metadata = if let Some(entry_id) = entry_id {
        match sqlx::query("SELECT DATE_FORMAT(e.created_at, '%Y-%m-%d %H:%i:%s') AS created, DATE_FORMAT(e.updated_at, '%Y-%m-%d %H:%i:%s') AS updated, w.timezone, w.date_format, w.time_format FROM content_entries e JOIN content_types t ON t.id = e.content_type_id JOIN workspaces w ON w.id = t.workspace_id WHERE e.id = ? AND t.id = ? AND w.id = ? AND w.owner_id = ?")
            .bind(entry_id).bind(item.id).bind(ctx.workspace_id).bind(ctx.user.id).fetch_optional(&state.pool).await {
            Ok(Some(row)) => {
                let Ok(timezone) = row.get::<&str, _>("timezone").parse::<chrono_tz::Tz>() else {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                };
                let (Some(created), Some(updated)) = (format_entry_date(row.get("created"), timezone, row.get("date_format"), row.get("time_format")), format_entry_date(row.get("updated"), timezone, row.get("date_format"), row.get("time_format"))) else {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                };
                entry_metadata(Some((&created, &updated)))
            },
            Ok(None) => return failure(StatusCode::NOT_FOUND, "Entry not found."),
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    } else {
        entry_metadata(None)
    };
    let links = format!(
        "{metadata}{}",
        permalink_links(item, values, entry_id.is_some() && error.is_none())
    );
    let body = entry_form(
        item,
        &definitions,
        values,
        &hidden(state, headers, ctx),
        entry_id,
        feedback,
        &links,
    );
    page(
        state,
        headers,
        ctx,
        "Entries",
        &body,
        Some(item.id),
        if error.is_some() {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::OK
        },
    )
    .await
}

async fn new_entry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    Ok(entry_page(&state, &headers, &ctx, &item, None, &Values::new(), None).await)
}

async fn edit_entry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, entry_id)): Path<(u64, u64)>,
    Query(flags): Query<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let row = database(sqlx::query("SELECT title, status, slug, CAST(data AS CHAR) AS data FROM content_entries WHERE id = ? AND content_type_id = ?")
        .bind(entry_id).bind(id).fetch_optional(&state.pool).await)?
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Entry not found."))?;
    let stored: Values = serde_json::from_str(row.get::<&str, _>("data")).map_err(|_| {
        failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read this entry.",
        )
    })?;
    let mut values: Values = stored
        .into_iter()
        .map(|(key, value)| (format!("f_{key}"), value))
        .collect();
    values.insert("title".into(), row.get("title"));
    values.insert("status".into(), row.get("status"));
    values.insert(
        "slug".into(),
        row.get::<Option<String>, _>("slug").unwrap_or_default(),
    );
    Ok(entry_page(
        &state,
        &headers,
        &ctx,
        &item,
        Some(entry_id),
        &values,
        (value(&flags, "saved") == "1").then_some(EntryFeedback::Saved),
    )
    .await)
}

fn delete_confirmation(item: &Collection, entry_id: u64, title: &str, hidden: &str) -> String {
    let id = item.id;
    let name = web::escape(&item.name);
    let title = web::escape(title);
    format!(
        r#"<section class="w-full"><nav class="entry-breadcrumbs" aria-label="Breadcrumb"><ol><li><a href="/">Dashboard</a></li><li><a href="/content-types/{id}/entries">{name}</a></li><li aria-current="page">Delete entry</li></ol></nav><section class="card"><h1>Delete entry?</h1><p class="intro">Permanently delete <strong>{title}</strong>? Its public page will also be removed. This cannot be undone.</p><form method="post" action="/content-types/{id}/entries/{entry_id}/delete">{hidden}<input type="hidden" name="confirm" value="delete"><div class="content-actions"><button class="entry-delete-confirm" type="submit">Delete permanently</button><a href="/content-types/{id}/entries/{entry_id}/edit">Cancel</a></div></form></section></section>"#
    )
}

async fn confirm_delete_entry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, entry_id)): Path<(u64, u64)>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let title = database(
        sqlx::query_scalar::<_, String>(
            "SELECT title FROM content_entries WHERE id = ? AND content_type_id = ?",
        )
        .bind(entry_id)
        .bind(id)
        .fetch_optional(&state.pool)
        .await,
    )?
    .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Entry not found."))?;
    let body = delete_confirmation(&item, entry_id, &title, &hidden(&state, &headers, &ctx));
    Ok(page(
        &state,
        &headers,
        &ctx,
        "Delete entry",
        &body,
        Some(id),
        StatusCode::OK,
    )
    .await)
}

async fn delete_entry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, entry_id)): Path<(u64, u64)>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    load_collection(&state.pool, ctx.workspace_id, id).await?;
    if value(&values, "confirm") != "delete"
        || values
            .keys()
            .any(|key| !["csrf", "workspace_id", "confirm"].contains(&key.as_str()))
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Confirm deletion before deleting this entry.",
        ));
    }
    let mut tx = database(state.pool.begin().await)?;
    database(
        sqlx::query("SELECT id FROM content_types WHERE id = ? AND workspace_id = ? FOR UPDATE")
            .bind(id)
            .bind(ctx.workspace_id)
            .fetch_one(&mut *tx)
            .await,
    )?;
    let result = database(
        sqlx::query("DELETE FROM content_entries WHERE id = ? AND content_type_id = ?")
            .bind(entry_id)
            .bind(id)
            .execute(&mut *tx)
            .await,
    )?;
    if result.rows_affected() == 0 {
        return Err(failure(StatusCode::NOT_FOUND, "Entry not found."));
    }
    database(tx.commit().await)?;
    Ok(web::redirect(
        &headers,
        &format!("/content-types/{id}/entries?deleted=1"),
    ))
}

async fn create_entry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    save_entry(&state, &headers, id, None, values).await
}

async fn update_entry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, entry_id)): Path<(u64, u64)>,
    Form(values): Form<Values>,
) -> PageResult {
    save_entry(&state, &headers, id, Some(entry_id), values).await
}

async fn save_entry(
    state: &AppState,
    headers: &HeaderMap,
    id: u64,
    entry_id: Option<u64>,
    values: Values,
) -> PageResult {
    let ctx = context(state, headers).await?;
    verify(state, headers, &ctx, &values)?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let mut tx = database(state.pool.begin().await)?;
    database(
        sqlx::query("SELECT id FROM content_types WHERE id = ? AND workspace_id = ? FOR UPDATE")
            .bind(id)
            .bind(ctx.workspace_id)
            .fetch_one(&mut *tx)
            .await,
    )?;
    let existing_slug = if let Some(entry_id) = entry_id {
        let row = database(
            sqlx::query(
                "SELECT id, slug FROM content_entries WHERE id = ? AND content_type_id = ?",
            )
            .bind(entry_id)
            .bind(id)
            .fetch_optional(&mut *tx)
            .await,
        )?
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Entry not found."))?;
        row.get::<Option<String>, _>("slug")
    } else {
        None
    };
    let definitions = fields(&mut *tx, id).await?;
    let data = match validate_entry(&definitions, &values) {
        Ok(data) => serde_json::to_string(&data).map_err(|_| {
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not save this entry.",
            )
        })?,
        Err(error) => {
            database(tx.rollback().await)?;
            return Ok(entry_page(
                state,
                headers,
                &ctx,
                &item,
                entry_id,
                &values,
                Some(EntryFeedback::Error(&error)),
            )
            .await);
        }
    };
    let requested_slug = value(&values, "slug").trim();
    let slug = if !requested_slug.is_empty() {
        requested_slug.to_owned()
    } else if let Some(slug) = existing_slug {
        slug
    } else {
        database(permalinks::available_slug(&mut tx, id, value(&values, "title")).await)?
    };
    let duplicate = database(sqlx::query_scalar::<_, u64>("SELECT id FROM content_entries WHERE content_type_id = ? AND slug = ? AND id <> ? LIMIT 1")
        .bind(id).bind(&slug).bind(entry_id.unwrap_or(0)).fetch_optional(&mut *tx).await)?;
    if duplicate.is_some() {
        database(tx.rollback().await)?;
        let mut response = entry_page(
            state,
            headers,
            &ctx,
            &item,
            entry_id,
            &values,
            Some(EntryFeedback::Error(
                "Another entry in this collection already uses that slug. Choose a different slug.",
            )),
        )
        .await;
        *response.status_mut() = StatusCode::CONFLICT;
        return Ok(response);
    }
    let saved_id = if let Some(entry_id) = entry_id {
        database(sqlx::query("UPDATE content_entries SET title = ?, status = ?, data = ?, slug = ?, updated_at = UTC_TIMESTAMP() WHERE id = ? AND content_type_id = ?")
            .bind(value(&values, "title").trim()).bind(value(&values, "status")).bind(data).bind(&slug).bind(entry_id).bind(id).execute(&mut *tx).await)?;
        entry_id
    } else {
        database(sqlx::query("INSERT INTO content_entries (content_type_id, title, status, data, slug, created_at, updated_at) VALUES (?, ?, ?, ?, ?, UTC_TIMESTAMP(), UTC_TIMESTAMP())")
            .bind(id).bind(value(&values, "title").trim()).bind(value(&values, "status")).bind(data).bind(&slug).execute(&mut *tx).await)?.last_insert_id()
    };
    database(tx.commit().await)?;
    Ok(web::redirect(
        headers,
        &format!("/content-types/{id}/entries/{saved_id}/edit?saved=1"),
    ))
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

    fn field(kind: &str) -> Field {
        Field {
            label: "Custom field".into(),
            key: "custom".into(),
            kind: kind.into(),
            required: false,
        }
    }

    fn values(input: &str) -> Values {
        [
            ("title".into(), "An entry".into()),
            ("status".into(), "draft".into()),
            ("f_custom".into(), input.into()),
        ]
        .into()
    }

    #[test]
    fn validates_collection_keys_and_field_values() {
        assert!(valid_key("blog-posts", b'-'));
        for key in ["", "0post", "../posts", "UPPER", "posts<script>"] {
            assert!(!valid_key(key, b'-'));
        }
        assert!(valid_key("publish_date", b'_'));
        for (kind, good, bad) in [
            ("text", "false", "bad\0text"),
            ("long_text", "line one\nline two", "bad\0text"),
            ("number", "-12.5", "NaN"),
            ("date", "2024-02-29", "2025-02-29"),
            ("url", "https://example.com/page", "javascript:alert(1)"),
            ("boolean", "true", "yes"),
        ] {
            assert!(
                validate_entry(&[field(kind)], &values(good)).is_ok(),
                "{kind}"
            );
            assert!(
                validate_entry(&[field(kind)], &values(bad)).is_err(),
                "{kind}"
            );
        }
        for date in [
            "0000-01-01",
            "2026-13-01",
            "2026-04-31",
            "2026-01-00",
            "ééééé",
        ] {
            assert!(!valid_date(date));
        }
        let mut required = field("text");
        required.required = true;
        assert!(validate_entry(&[required], &values("  ")).is_err());
        assert!(validate_entry(&[field("text")], &values(&"x".repeat(501))).is_err());
        assert!(validate_entry(&[field("long_text")], &values(&"x".repeat(10001))).is_err());
        let mut unknown = values("valid");
        unknown.insert("f_unknown".into(), "value".into());
        assert!(validate_entry(&[field("text")], &unknown).is_err());
    }

    #[test]
    fn entry_dates_use_saved_date_and_time_formats() {
        assert_eq!(
            format_entry_date("2026-12-26 13:45:30", chrono_tz::UTC, "dmy_slash", "12h").unwrap(),
            "26/12/2026 1:45 PM UTC"
        );
        assert_eq!(
            format_entry_date(
                "2026-12-26 00:05:30",
                chrono_tz::UTC,
                "day_month",
                "12h_seconds"
            )
            .unwrap(),
            "26 December 2026 12:05:30 AM UTC"
        );
        assert_eq!(
            format_entry_date("2026-12-26 12:00:00", chrono_tz::UTC, "mdy_slash", "12h").unwrap(),
            "12/26/2026 12:00 PM UTC"
        );
        assert_eq!(
            format_entry_date(
                "2026-12-26 13:45:30",
                chrono_tz::UTC,
                "dmy_dash",
                "24h_seconds"
            )
            .unwrap(),
            "26-12-2026 13:45:30 UTC"
        );
        for (date, _, _) in workspaces::DATE_FORMATS {
            for (time, _, _) in workspaces::TIME_FORMATS {
                assert!(
                    format_entry_date("2026-12-26 13:45:30", chrono_tz::UTC, date, time).is_some()
                );
            }
        }
        assert!(format_entry_date("2026-12-26 13:45:30", chrono_tz::UTC, "%Q", "24h").is_none());
        assert!(format_entry_date("2026-12-26 13:45:30", chrono_tz::UTC, "ymd", "%Q").is_none());
    }

    #[test]
    fn entry_dates_follow_workspace_timezone_and_daylight_saving() {
        let amsterdam = chrono_tz::Europe::Amsterdam;
        assert_eq!(
            format_entry_date("2026-12-26 12:40:00", amsterdam, "ymd", "24h").unwrap(),
            "2026-12-26 13:40 CET"
        );
        assert_eq!(
            format_entry_date("2026-07-26 12:40:00", amsterdam, "ymd", "24h").unwrap(),
            "2026-07-26 14:40 CEST"
        );
        assert_eq!(
            format_entry_date("2026-12-31 23:30:00", amsterdam, "ymd", "24h").unwrap(),
            "2027-01-01 00:30 CET"
        );
        assert_eq!(
            format_entry_date("2026-03-29 00:59:00", amsterdam, "ymd", "24h").unwrap(),
            "2026-03-29 01:59 CET"
        );
        assert_eq!(
            format_entry_date("2026-03-29 01:00:00", amsterdam, "ymd", "24h").unwrap(),
            "2026-03-29 03:00 CEST"
        );
        assert_eq!(
            format_entry_date(
                "2026-12-26 12:40:00",
                chrono_tz::Asia::Kolkata,
                "ymd",
                "24h"
            )
            .unwrap(),
            "2026-12-26 18:10 IST"
        );
        assert_eq!(
            format_entry_date("2026-12-26 12:40:00", chrono_tz::UTC, "ymd", "24h").unwrap(),
            "2026-12-26 12:40 UTC"
        );
        assert!(format_entry_date("2026-02-30 12:00:00", amsterdam, "ymd", "24h").is_none());
    }

    #[test]
    fn sidebar_metadata_shows_saved_dates_and_unsaved_state() {
        let html = entry_metadata(Some(("2026-12-25 10:00 UTC", "2026-12-26 12:00 UTC")));
        assert!(html.contains("<dt>Created</dt><dd>2026-12-25 10:00 UTC</dd>"));
        assert!(html.contains("<dt>Last changed</dt><dd>2026-12-26 12:00 UTC</dd>"));
        assert_eq!(entry_metadata(None).matches("Not saved yet").count(), 2);
        assert!(!entry_metadata(Some(("<script>", "<script>"))).contains("<script>"));
    }

    #[test]
    fn list_preview_requires_a_published_entry_and_uses_its_workspace() {
        let mut item = Collection {
            id: 1,
            workspace_id: 7,
            permalink_pattern: Some("/post/{slug}".into()),
            name: "Posts".into(),
            slug: "posts".into(),
            description: String::new(),
            theme: None,
        };
        let html = entry_list_preview(&item, "published", Some("first-post"));
        assert!(html.contains("href=\"/sites/7/post/first-post\""));
        assert!(html.contains(">Preview</a>"));
        assert!(html.contains("target=\"_blank\" rel=\"noopener noreferrer\""));
        assert!(html.contains("<svg"));
        assert!(entry_list_preview(&item, "draft", Some("first-post")).is_empty());
        assert!(entry_list_preview(&item, "published", None).is_empty());
        assert!(entry_list_preview(&item, "published", Some("../login")).is_empty());
        item.workspace_id = 42;
        assert!(
            entry_list_preview(&item, "published", Some("first-post"))
                .contains("href=\"/sites/42/post/first-post\"")
        );
        item.permalink_pattern = None;
        assert!(entry_list_preview(&item, "published", Some("first-post")).is_empty());
    }

    #[test]
    fn published_permalink_actions_are_in_the_sidebar() {
        let item = Collection {
            id: 1,
            workspace_id: 1,
            permalink_pattern: Some("/post/{slug}".into()),
            name: "Posts".into(),
            slug: "posts".into(),
            description: String::new(),
            theme: None,
        };
        let mut input = values("test");
        input.insert("slug".into(), "entry-1".into());
        input.insert("status".into(), "published".into());
        let links = permalink_links(&item, &input, true);
        let html = entry_form(&item, &[], &input, "", Some(1), None, &links);
        assert!(html.contains(">Save</button>"));
        assert!(!html.contains(">Save entry</button>"));
        assert!(html.contains("class=\"entry-permalink-input\""));
        assert!(html.contains("<span>/post/</span>"));
        assert!(html.contains("type=\"radio\" name=\"status\" value=\"published\" checked"));
        assert!(!html.contains("Total submitted form limit"));
        assert!(html.contains("<summary aria-label=\"Edit permalink\""));
        assert!(html.contains("class=\"entry-permalink-value\" href=\"/sites/1/post/entry-1\""));
        let (main, sidebar) = html
            .split_once("<aside class=\"entry-publish card\"")
            .unwrap();
        assert!(!main.contains("entry-public-links"));
        assert!(sidebar.contains("entry-public-links"));
        assert!(sidebar.contains("Preview</span>"));
        assert!(!sidebar.contains("Open on workspace domain"));
        assert_eq!(sidebar.matches("target=\"_blank\"").count(), 1);
        assert!(sidebar.contains("href=\"/sites/1/post/entry-1\""));
        assert!(sidebar.contains("<svg"));
        assert!(!sidebar.contains("Public preview"));
    }

    #[test]
    fn entry_save_feedback_and_delete_confirmation_are_safe() {
        let item = Collection {
            id: 1,
            workspace_id: 1,
            permalink_pattern: None,
            name: "Posts".into(),
            slug: "posts".into(),
            description: String::new(),
            theme: None,
        };
        let html = entry_form(
            &item,
            &[],
            &Values::new(),
            "",
            Some(2),
            Some(EntryFeedback::Saved),
            "",
        );
        assert!(html.contains("role=\"status\">Entry saved."));
        assert!(html.contains("href=\"/content-types/1/entries/2/delete\""));
        assert!(
            !entry_form(&item, &[], &Values::new(), "", None, None, "")
                .contains("Delete entry</a>")
        );
        let confirm = delete_confirmation(&item, 2, "<script>alert(1)</script>", "test-token");
        assert!(!confirm.contains("<script>"));
        assert!(confirm.contains("&lt;script&gt;"));
        assert!(confirm.contains("method=\"post\""));
        assert!(confirm.contains("name=\"confirm\" value=\"delete\""));
        assert!(confirm.contains("Delete permanently"));
        assert!(confirm.contains("href=\"/content-types/1/entries/2/edit\">Cancel"));
    }

    #[test]
    fn escapes_editor_values_and_collection_names() {
        let malicious = "\"><script>alert(1)</script>";
        let item = Collection {
            id: 1,
            workspace_id: 1,
            permalink_pattern: None,
            name: malicious.into(),
            slug: "posts".into(),
            description: "".into(),
            theme: None,
        };
        let html = entry_form(
            &item,
            &[field("long_text")],
            &values(malicious),
            "",
            None,
            Some(EntryFeedback::Error(malicious)),
            "",
        );
        assert!(html.contains("aria-label=\"Breadcrumb\""));
        assert!(html.contains("class=\"entry-publish card\""));
        assert!(html.contains("id=\"permalink-editor\""));
        assert!(!html.contains("Back to entries"));
        assert!(!html.contains("max-w-"));
        assert!(!collection_form(&Values::new(), "", None).contains("max-w-"));
        assert!(!html.contains("<script>alert(1)</script>"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(
            entry_form(
                &item,
                &[field("text")],
                &values("false"),
                "",
                Some(1),
                None,
                ""
            )
            .contains("value=\"false\"")
        );
    }

    async fn request(
        app: &Router,
        method: &str,
        path: &str,
        body: &str,
        cookies: &str,
        content_type: &str,
    ) -> (StatusCode, HeaderMap, String) {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::COOKIE, cookies)
                    .header(header::CONTENT_TYPE, content_type)
                    .body(Body::from(body.to_owned()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = String::from_utf8(
            to_bytes(response.into_body(), 524288)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        (status, headers, body)
    }

    async fn public_request(
        app: &Router,
        method: &str,
        path: &str,
        host: &str,
    ) -> (StatusCode, HeaderMap, String) {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::HOST, host)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = String::from_utf8(
            to_bytes(response.into_body(), 524288)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        (status, headers, body)
    }

    #[tokio::test]
    #[ignore = "requires a dedicated MySQL database in TEST_DATABASE_URL"]
    async fn mysql_collections_entries_and_workspace_isolation() {
        let pool = MySqlPoolOptions::new()
            .connect(&std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required"))
            .await
            .unwrap();
        super::super::initialize(&pool).await.unwrap();
        let app = super::super::router(pool.clone(), true).await.unwrap();
        let form = "application/x-www-form-urlencoded";
        assert_eq!(
            request(&app, "GET", "/content-types", "", "", form).await.0,
            StatusCode::SEE_OTHER
        );
        let mut users = Vec::new();
        for _ in 0..2 {
            let name = format!("col_{}", &super::super::new_token()[..16]);
            let registration = serde_json::json!({"email": format!("{name}@example.com"), "username": name, "password": "long-test-password"}).to_string();
            assert_eq!(
                request(
                    &app,
                    "POST",
                    "/auth/register",
                    &registration,
                    "",
                    "application/json"
                )
                .await
                .0,
                StatusCode::CREATED
            );
            let login = serde_json::json!({"identifier": name, "password": "long-test-password"})
                .to_string();
            let (status, headers, _) =
                request(&app, "POST", "/auth/login", &login, "", "application/json").await;
            assert_eq!(status, StatusCode::OK);
            let session = headers
                .get_all(header::SET_COOKIE)
                .iter()
                .find_map(|value| {
                    value
                        .to_str()
                        .ok()
                        .filter(|value| value.starts_with("ord_session="))
                })
                .unwrap()
                .split(';')
                .next()
                .unwrap();
            let token = super::super::new_token();
            let cookies = format!("{session}; __Host-ord_csrf={token}");
            let user_id: u64 = sqlx::query_scalar("SELECT id FROM users WHERE username = ?")
                .bind(&name)
                .fetch_one(&pool)
                .await
                .unwrap();
            let site = sqlx::query("INSERT INTO workspaces (owner_id, domain, site_title, timezone, site_language, created_at) VALUES (?, ?, 'Test site', 'UTC', 'en', UTC_TIMESTAMP())")
                .bind(user_id).bind(format!("{}.example.com", name.replace('_', "-"))).execute(&pool).await.unwrap().last_insert_id();
            assert_eq!(
                request(
                    &app,
                    "GET",
                    &format!("/workspaces/{site}"),
                    "",
                    &cookies,
                    form
                )
                .await
                .0,
                StatusCode::OK
            );
            users.push((user_id, site, cookies, token));
        }
        let (user_id, site, cookies, token) = &users[0];
        let hidden = format!("csrf={token}&workspace_id={site}");
        let collection_input =
            format!("{hidden}&name=Articles&slug=articles&description=Our+articles");
        let (status, headers, _) = request(
            &app,
            "POST",
            "/content-types/new",
            &collection_input,
            cookies,
            form,
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let collection_path = headers[header::LOCATION].to_str().unwrap();
        let id: u64 = collection_path.rsplit('/').next().unwrap().parse().unwrap();
        assert_eq!(
            request(
                &app,
                "POST",
                "/content-types/new",
                &collection_input,
                cookies,
                form
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        for (key, kind, required) in [
            ("summary", "text", true),
            ("body", "long_text", false),
            ("amount", "number", false),
            ("date", "date", false),
            ("website", "url", false),
            ("featured", "boolean", false),
        ] {
            let input = format!(
                "{hidden}&label={key}&key={key}&kind={kind}{}",
                if required { "&required=true" } else { "" }
            );
            assert_eq!(
                request(
                    &app,
                    "POST",
                    &format!("{collection_path}/fields"),
                    &input,
                    cookies,
                    form
                )
                .await
                .0,
                StatusCode::SEE_OTHER
            );
        }
        let (_, _, html) = request(&app, "GET", "/", "", cookies, form).await;
        assert!(html.contains(&format!("href=\"{collection_path}/entries\"")));
        assert!(html.contains("Articles"));
        let create_path = format!("{collection_path}/entries/new");
        for extra in [
            "f_summary=",
            "f_summary=ok&f_amount=NaN",
            "f_summary=ok&f_date=2025-02-29",
            "f_summary=ok&f_website=javascript:alert(1)",
            "f_summary=ok&f_unknown=value",
        ] {
            let input = format!("{hidden}&title=Preserved+title&status=draft&{extra}");
            let (status, _, html) =
                request(&app, "POST", &create_path, &input, cookies, form).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert!(html.contains("Preserved title"));
        }
        assert_eq!(
            request(
                &app,
                "POST",
                &create_path,
                &format!("workspace_id={site}&title=Invalid&status=draft&f_summary=ok"),
                cookies,
                form
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let large_body = "x".repeat(6000);
        let input = format!(
            "{hidden}&title=First+entry&status=draft&f_summary=false&f_body={large_body}&f_amount=12.5&f_date=2024-02-29&f_website=https://example.com"
        );
        let (status, saved_headers, _) =
            request(&app, "POST", &create_path, &input, cookies, form).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let entry_id: u64 =
            sqlx::query_scalar("SELECT id FROM content_entries WHERE content_type_id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let edit_path = format!("{collection_path}/entries/{entry_id}/edit");
        assert_eq!(
            saved_headers[header::LOCATION],
            format!("{edit_path}?saved=1")
        );
        let (status, _, html) = request(
            &app,
            "GET",
            &format!("{edit_path}?saved=1"),
            "",
            cookies,
            form,
        )
        .await;
        assert!(html.contains("Entry saved."));
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("name=\"f_summary\" value=\"false\""));
        assert!(html.contains(&large_body));
        assert_eq!(
            request(
                &app,
                "POST",
                &format!("{collection_path}/fields"),
                &format!("{hidden}&label=Late&key=late&kind=text"),
                cookies,
                form
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        let update = format!(
            "{hidden}&title=Updated+entry&status=published&f_summary=Updated&f_featured=true"
        );
        let (status, updated_headers, _) =
            request(&app, "POST", &edit_path, &update, cookies, form).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            updated_headers[header::LOCATION],
            format!("{edit_path}?saved=1")
        );
        let (_, _, saved) = request(
            &app,
            "GET",
            &format!("{edit_path}?saved=1"),
            "",
            cookies,
            form,
        )
        .await;
        assert!(saved.contains("Entry saved."));
        assert!(saved.contains("Updated entry"));
        let (_, _, html) = request(
            &app,
            "GET",
            &format!("{collection_path}/entries"),
            "",
            cookies,
            form,
        )
        .await;
        assert!(html.contains("Updated entry"));
        assert!(html.contains("published"));
        assert!(html.contains(&format!(
            "class=\"workspace-nav-item active\" href=\"{collection_path}/entries\""
        )));
        let (_, other_site, other_cookies, other_token) = &users[1];
        for path in [
            collection_path.to_owned(),
            create_path.clone(),
            edit_path.clone(),
            format!("{collection_path}/entries"),
        ] {
            assert_eq!(
                request(&app, "GET", &path, "", other_cookies, form).await.0,
                StatusCode::NOT_FOUND
            );
        }
        let forged = format!(
            "csrf={other_token}&workspace_id={other_site}&title=Stolen&status=draft&f_summary=bad"
        );
        assert_eq!(
            request(&app, "POST", &edit_path, &forged, other_cookies, form)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        let (_, _, html) = request(&app, "GET", "/", "", other_cookies, form).await;
        assert!(!html.contains("Articles"));
        let second_site = sqlx::query("INSERT INTO workspaces (owner_id, domain, site_title, timezone, site_language, created_at) VALUES (?, ?, 'Second site', 'UTC', 'en', UTC_TIMESTAMP())")
            .bind(user_id).bind(format!("second-{site}.example.com")).execute(&pool).await.unwrap().last_insert_id();
        assert_eq!(
            request(
                &app,
                "GET",
                &format!("/workspaces/{second_site}"),
                "",
                cookies,
                form
            )
            .await
            .0,
            StatusCode::OK
        );
        let (_, _, html) = request(&app, "GET", "/", "", cookies, form).await;
        assert!(html.contains("Second site"));
        assert!(!html.contains("Articles"));
        assert_eq!(
            request(&app, "GET", &edit_path, "", cookies, form).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(
                &app,
                "POST",
                "/content-types/new",
                &collection_input,
                cookies,
                form
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        let second_collection =
            format!("csrf={token}&workspace_id={second_site}&name=Products&slug=articles");
        assert_eq!(
            request(
                &app,
                "POST",
                "/content-types/new",
                &second_collection,
                cookies,
                form
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        request(
            &app,
            "GET",
            &format!("/workspaces/{site}"),
            "",
            cookies,
            form,
        )
        .await;
        let (status, _, html) = request(&app, "GET", &edit_path, "", cookies, form).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("Updated entry"));
        assert!(!html.contains(">Products</span>"));
        let initial_slug: String =
            sqlx::query_scalar("SELECT slug FROM content_entries WHERE id = ?")
                .bind(entry_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(initial_slug, "first-entry");
        let public_path = "/blog/first-entry";
        let preview = format!("/sites/{site}{public_path}");
        assert_eq!(
            request(&app, "GET", &preview, "", "", form).await.0,
            StatusCode::NOT_FOUND
        );
        let pattern_path = format!("{collection_path}/permalink");
        for pattern in [
            "/{slug}",
            "/login/{slug}",
            "/blog/../{slug}",
            "https://example.com/{slug}",
            "/blog/{slug}/{slug}",
        ] {
            let input = format!("{hidden}&permalink_pattern={pattern}");
            assert_eq!(
                request(&app, "POST", &pattern_path, &input, cookies, form)
                    .await
                    .0,
                StatusCode::BAD_REQUEST
            );
        }
        let enable = format!("{hidden}&permalink_pattern=/blog/{{slug}}");
        assert_eq!(
            request(
                &app,
                "POST",
                &pattern_path,
                "permalink_pattern=/blog/{slug}",
                cookies,
                form
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let other_enable = format!(
            "csrf={other_token}&workspace_id={other_site}&permalink_pattern=/blog/{{slug}}"
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &pattern_path,
                &other_enable,
                other_cookies,
                form
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(&app, "POST", &pattern_path, &enable, cookies, form)
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        let (status, headers, body) = request(&app, "GET", &preview, "", "", form).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("Updated entry"));
        assert!(body.contains("Updated"));
        assert!(!body.contains("dashboard-sidebar"));
        assert!(!body.contains("ord_session"));
        assert!(!headers.contains_key(header::SET_COOKIE));
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        let domain: String = sqlx::query_scalar("SELECT domain FROM workspaces WHERE id = ?")
            .bind(site)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            public_request(&app, "GET", public_path, &domain).await.0,
            StatusCode::OK
        );
        assert_eq!(
            public_request(
                &app,
                "GET",
                public_path,
                &format!("{}:18765", domain.to_uppercase())
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            public_request(&app, "GET", public_path, "unknown.example.com")
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        let (status, _, body) = public_request(&app, "HEAD", public_path, &domain).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.is_empty());
        assert_eq!(
            public_request(&app, "POST", public_path, &domain).await.0,
            StatusCode::METHOD_NOT_ALLOWED
        );
        for path in [
            format!("/sites/{other_site}{public_path}"),
            format!("/sites/{site}/blog/%66irst-entry"),
            format!("/sites/{site}/blog/first-entry/"),
        ] {
            assert_eq!(
                request(&app, "GET", &path, "", "", form).await.0,
                StatusCode::NOT_FOUND
            );
        }
        let draft = format!("{hidden}&title=Private+draft&status=draft&f_summary=Secret");
        assert_eq!(
            request(&app, "POST", &edit_path, &draft, cookies, form)
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        let (status, _, body) = request(&app, "GET", &preview, "", cookies, form).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(!body.contains("Private draft"));
        assert!(!body.contains("Secret"));
        let (_, _, draft_listing) = request(
            &app,
            "GET",
            &format!("{collection_path}/entries"),
            "",
            cookies,
            form,
        )
        .await;
        assert!(!draft_listing.contains(">Preview</a>"));
        assert_eq!(
            public_request(&app, "GET", public_path, &domain).await.0,
            StatusCode::NOT_FOUND
        );
        let publish = format!(
            "{hidden}&title=Public+post&status=published&slug=custom-post&f_summary=%3Cscript%3Ealert(1)%3C%2Fscript%3E"
        );
        assert_eq!(
            request(&app, "POST", &edit_path, &publish, cookies, form)
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            request(&app, "GET", &preview, "", "", form).await.0,
            StatusCode::NOT_FOUND
        );
        let custom_preview = format!("/sites/{site}/blog/custom-post");
        let (status, _, body) = request(&app, "GET", &custom_preview, "", "", form).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!body.contains("<script>"));
        sqlx::query("UPDATE workspaces SET timezone = 'Europe/Amsterdam' WHERE id = ?")
            .bind(site)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE content_entries SET created_at = '2026-01-10 23:30:00', updated_at = '2026-07-10 23:30:00' WHERE id = ?")
            .bind(entry_id).execute(&pool).await.unwrap();
        let (_, _, editor) = request(&app, "GET", &edit_path, "", cookies, form).await;
        assert!(editor.contains("2026-01-11 00:30 CET"));
        assert!(editor.contains("2026-07-11 01:30 CEST"));
        assert!(editor.contains(&format!("href=\"{custom_preview}\"")));
        assert!(!editor.contains("Open on workspace domain"));
        assert!(editor.contains("<dt>Created</dt>"));
        assert!(editor.contains("<dt>Last changed</dt>"));
        sqlx::query(
            "UPDATE workspaces SET date_format = 'dmy_slash', time_format = '12h' WHERE id = ?",
        )
        .bind(site)
        .execute(&pool)
        .await
        .unwrap();
        let (_, _, formatted) = request(&app, "GET", &edit_path, "", cookies, form).await;
        assert!(formatted.contains("11/01/2026 12:30 AM CET"));
        assert!(formatted.contains("11/07/2026 1:30 AM CEST"));
        let (_, _, listing) = request(
            &app,
            "GET",
            &format!("{collection_path}/entries"),
            "",
            cookies,
            form,
        )
        .await;
        assert!(listing.contains("11/07/2026 1:30 AM CEST"));
        assert!(listing.contains(&format!("href=\"{custom_preview}\"")));
        assert!(listing.contains(">Preview</a>"));
        sqlx::query("UPDATE workspaces SET timezone = 'Asia/Kolkata' WHERE id = ?")
            .bind(site)
            .execute(&pool)
            .await
            .unwrap();
        let (_, _, changed_timezone) = request(&app, "GET", &edit_path, "", cookies, form).await;
        assert!(changed_timezone.contains("11/01/2026 5:00 AM IST"));
        assert!(changed_timezone.contains("11/07/2026 5:00 AM IST"));
        let duplicate =
            format!("{hidden}&title=Duplicate&status=draft&slug=custom-post&f_summary=valid");
        let (status, _, body) =
            request(&app, "POST", &create_path, &duplicate, cookies, form).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(body.contains("value=\"Duplicate\""));
        let invalid_slug =
            format!("{hidden}&title=Invalid&status=draft&slug=../login&f_summary=valid");
        assert_eq!(
            request(&app, "POST", &create_path, &invalid_slug, cookies, form)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        for _ in 0..2 {
            let input = format!("{hidden}&title=Same+title&status=draft&f_summary=valid");
            assert_eq!(
                request(&app, "POST", &create_path, &input, cookies, form)
                    .await
                    .0,
                StatusCode::SEE_OTHER
            );
        }
        let generated: Vec<String> = sqlx::query_scalar("SELECT slug FROM content_entries WHERE content_type_id = ? AND title = 'Same title' ORDER BY id")
            .bind(id).fetch_all(&pool).await.unwrap();
        assert_eq!(generated, ["same-title", "same-title-2"]);
        let conflict = format!("{hidden}&name=News&slug=news&permalink_pattern=/blog/{{slug}}");
        assert_eq!(
            request(&app, "POST", "/content-types/new", &conflict, cookies, form)
                .await
                .0,
            StatusCode::CONFLICT
        );
        let (_, headers, _) = request(
            &app,
            "POST",
            "/content-types/new",
            &format!("{hidden}&name=News&slug=news"),
            cookies,
            form,
        )
        .await;
        let news_path = headers[header::LOCATION].to_str().unwrap();
        assert_eq!(
            request(
                &app,
                "POST",
                &format!("{news_path}/permalink"),
                &enable,
                cookies,
                form
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        let second_collection_id: u64 = sqlx::query_scalar(
            "SELECT id FROM content_types WHERE workspace_id = ? AND slug = 'articles'",
        )
        .bind(second_site)
        .fetch_one(&pool)
        .await
        .unwrap();
        request(
            &app,
            "GET",
            &format!("/workspaces/{second_site}"),
            "",
            cookies,
            form,
        )
        .await;
        let second_hidden = format!("csrf={token}&workspace_id={second_site}");
        assert_eq!(
            request(
                &app,
                "POST",
                &format!("/content-types/{second_collection_id}/permalink"),
                &format!("{second_hidden}&permalink_pattern=/blog/{{slug}}"),
                cookies,
                form
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &format!("/content-types/{second_collection_id}/entries/new"),
                &format!(
                    "{second_hidden}&title=Different+workspace&status=published&slug=custom-post"
                ),
                cookies,
                form
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        let second_preview = format!("/sites/{second_site}/blog/custom-post");
        let (_, _, body) = request(&app, "GET", &second_preview, "", "", form).await;
        assert!(body.contains("Different workspace"));
        assert!(!body.contains("Public post"));
        let (_, _, body) = public_request(&app, "GET", "/blog/custom-post", &domain).await;
        assert!(body.contains("Public post"));
        assert!(!body.contains("Different workspace"));
        sqlx::query("UPDATE workspaces SET domain = ? WHERE id = ?")
            .bind(&domain)
            .bind(other_site)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            public_request(&app, "GET", "/blog/custom-post", &domain)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(&app, "GET", &custom_preview, "", "", form).await.0,
            StatusCode::OK
        );
        request(
            &app,
            "GET",
            &format!("/workspaces/{site}"),
            "",
            cookies,
            form,
        )
        .await;
        assert_eq!(
            request(
                &app,
                "POST",
                &pattern_path,
                &format!("{hidden}&permalink_pattern=/posts/{{slug}}"),
                cookies,
                form
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            request(&app, "GET", &custom_preview, "", "", form).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(
                &app,
                "GET",
                &format!("/sites/{site}/posts/custom-post"),
                "",
                "",
                form
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &pattern_path,
                &format!("{hidden}&permalink_pattern="),
                cookies,
                form
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            request(
                &app,
                "GET",
                &format!("/sites/{site}/posts/custom-post"),
                "",
                "",
                form
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        let news_id: u64 = news_path.rsplit('/').next().unwrap().parse().unwrap();
        let legacy_id = sqlx::query("INSERT INTO content_entries (content_type_id, title, status, data, created_at, updated_at) VALUES (?, 'Legacy private', 'published', '{}', UTC_TIMESTAMP(), UTC_TIMESTAMP())")
            .bind(news_id).execute(&pool).await.unwrap().last_insert_id();
        super::super::permalinks::initialize(&pool).await.unwrap();
        let legacy_slug: String =
            sqlx::query_scalar("SELECT slug FROM content_entries WHERE id = ?")
                .bind(legacy_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(legacy_slug, format!("entry-{legacy_id}"));
        let pattern: Option<String> =
            sqlx::query_scalar("SELECT permalink_pattern FROM content_types WHERE id = ?")
                .bind(news_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(pattern.is_none());
        assert_eq!(
            request(&app, "POST", &pattern_path, &enable, cookies, form)
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        let delete_path = format!("{collection_path}/entries/{entry_id}/delete");
        let confirmation = format!("{hidden}&confirm=delete");
        assert_eq!(
            request(&app, "GET", &delete_path, "", "", form).await.0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            request(&app, "POST", &delete_path, &confirmation, "", form)
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            request(&app, "GET", &delete_path, "", other_cookies, form)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        let other_confirmation =
            format!("csrf={other_token}&workspace_id={other_site}&confirm=delete");
        assert_eq!(
            request(
                &app,
                "POST",
                &delete_path,
                &other_confirmation,
                other_cookies,
                form
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        let (status, _, confirm) = request(&app, "GET", &delete_path, "", cookies, form).await;
        assert_eq!(status, StatusCode::OK);
        assert!(confirm.contains("Delete entry?"));
        assert!(confirm.contains("Public post"));
        assert!(confirm.contains("Cancel"));
        assert_eq!(
            request(&app, "GET", &custom_preview, "", "", form).await.0,
            StatusCode::OK
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &delete_path,
                &format!("workspace_id={site}&confirm=delete"),
                cookies,
                form
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(&app, "POST", &delete_path, &hidden, cookies, form)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        let wrong_collection_delete = format!("{news_path}/entries/{entry_id}/delete");
        assert_eq!(
            request(&app, "GET", &wrong_collection_delete, "", cookies, form)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &wrong_collection_delete,
                &confirmation,
                cookies,
                form
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        request(
            &app,
            "GET",
            &format!("/workspaces/{second_site}"),
            "",
            cookies,
            form,
        )
        .await;
        assert_eq!(
            request(&app, "POST", &delete_path, &confirmation, cookies, form)
                .await
                .0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &delete_path,
                &format!("{second_hidden}&confirm=delete"),
                cookies,
                form
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        request(
            &app,
            "GET",
            &format!("/workspaces/{site}"),
            "",
            cookies,
            form,
        )
        .await;
        let remaining: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM content_entries WHERE id = ?")
                .bind(entry_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(remaining, 1);
        let (_, _, listing) = request(
            &app,
            "GET",
            &format!("{collection_path}/entries"),
            "",
            cookies,
            form,
        )
        .await;
        assert!(listing.contains(&format!("href=\"{delete_path}\"")));
        assert!(listing.contains("aria-label=\"Delete entry: Public post\""));
        let (status, headers, _) =
            request(&app, "POST", &delete_path, &confirmation, cookies, form).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            headers[header::LOCATION],
            format!("{collection_path}/entries?deleted=1")
        );
        let (_, _, listing) = request(
            &app,
            "GET",
            &format!("{collection_path}/entries?deleted=1"),
            "",
            cookies,
            form,
        )
        .await;
        assert!(listing.contains("Entry deleted."));
        assert!(!listing.contains("Public post"));
        assert_eq!(
            request(&app, "GET", &edit_path, "", cookies, form).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(&app, "GET", &delete_path, "", cookies, form)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(&app, "POST", &delete_path, &confirmation, cookies, form)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(&app, "GET", &custom_preview, "", "", form).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(&app, "GET", &second_preview, "", "", form).await.0,
            StatusCode::OK
        );
        for (user, _, _, _) in users {
            sqlx::query("DELETE FROM users WHERE id = ?")
                .bind(user)
                .execute(&pool)
                .await
                .unwrap();
        }
    }
}
