use super::{AppState, User, permalinks, web, workspaces};
use axum::{
    Form, Json, Router,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use sqlx::{MySqlPool, Row};
use std::{
    collections::{BTreeSet, HashMap},
    sync::LazyLock,
};

pub(super) const KINDS: &[(&str, &str)] = &[
    ("text", "Text"),
    ("long_text", "Long text"),
    ("number", "Number"),
    ("date", "Date"),
    ("boolean", "Checkbox"),
    ("url", "URL"),
    ("media", "Media"),
    ("rich_text", "Rich text (WYSIWYG)"),
    ("blocks", "Content blocks"),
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
            config JSON NULL,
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
        "CREATE TABLE IF NOT EXISTS content_entry_relations (
            entry_id BIGINT UNSIGNED NOT NULL,
            target_id BIGINT UNSIGNED NOT NULL,
            PRIMARY KEY (entry_id, target_id),
            INDEX related_entries (target_id, entry_id),
            FOREIGN KEY (entry_id) REFERENCES content_entries(id) ON DELETE CASCADE,
            FOREIGN KEY (target_id) REFERENCES content_entries(id) ON DELETE CASCADE
        ) ENGINE=InnoDB",
    ] {
        sqlx::query(&crate::db::sql(statement))
            .execute(pool)
            .await?;
    }
    // Older installs allowed only one target per entry. Keep the existing rows,
    // reverse index and both cascading foreign keys when widening the key.
    let multi_target: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.STATISTICS
         WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ?
         AND INDEX_NAME = 'PRIMARY' AND COLUMN_NAME = 'target_id'",
    )
    .bind(crate::db::table("content_entry_relations"))
    .fetch_one(pool)
    .await?;
    if multi_target == 0 {
        sqlx::query(&crate::db::sql(
            "ALTER TABLE content_entry_relations DROP PRIMARY KEY, ADD PRIMARY KEY (entry_id, target_id)",
        ))
        .execute(pool)
        .await?;
    }
    let exists: i64 = sqlx::query_scalar(&crate::db::sql("SELECT COUNT(*) FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? AND COLUMN_NAME = ?"))
        .bind(crate::db::table("content_fields"))
        .bind("config")
        .fetch_one(pool)
        .await?;
    if exists == 0 {
        sqlx::query(&crate::db::sql(
            "ALTER TABLE content_fields ADD COLUMN config JSON NULL",
        ))
        .execute(pool)
        .await?;
    }
    let exists: i64 = sqlx::query_scalar(&crate::db::sql(
        "SELECT COUNT(*) FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? AND COLUMN_NAME = 'icon'",
    )).bind(crate::db::table("content_types")).fetch_one(pool).await?;
    if exists == 0 {
        sqlx::query(&crate::db::sql(
            "ALTER TABLE content_types ADD COLUMN icon VARCHAR(100) CHARACTER SET ascii NOT NULL DEFAULT ''",
        )).execute(pool).await?;
    }
    let exists: i64 = sqlx::query_scalar(&crate::db::sql(
        "SELECT COUNT(*) FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? AND COLUMN_NAME = 'list_columns'",
    )).bind(crate::db::table("content_types")).fetch_one(pool).await?;
    if exists == 0 {
        sqlx::query(&crate::db::sql(
            "ALTER TABLE content_types ADD COLUMN list_columns JSON NULL",
        ))
        .execute(pool)
        .await?;
    }
    let exists: i64 = sqlx::query_scalar(&crate::db::sql(
        "SELECT COUNT(*) FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? AND COLUMN_NAME = 'hidden'",
    )).bind(crate::db::table("content_entries")).fetch_one(pool).await?;
    if exists == 0 {
        sqlx::query(&crate::db::sql(
            "ALTER TABLE content_entries ADD COLUMN hidden TINYINT(1) NOT NULL DEFAULT 0",
        ))
        .execute(pool)
        .await?;
    }
    let exists: i64 = sqlx::query_scalar(&crate::db::sql(
        "SELECT COUNT(*) FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? AND COLUMN_NAME = 'template'",
    )).bind(crate::db::table("content_entries")).fetch_one(pool).await?;
    if exists == 0 {
        sqlx::query(&crate::db::sql(
            "ALTER TABLE content_entries ADD COLUMN template VARCHAR(80) CHARACTER SET ascii NOT NULL DEFAULT ''",
        ))
        .execute(pool)
        .await?;
    }
    Ok(())
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/ord-manage/content-types", get(list))
        .route(
            "/ord-manage/content-types/new",
            get(new_collection).post(create_collection),
        )
        .route("/ord-manage/content-types/{id}", get(collection))
        .route(
            "/ord-manage/content-types/{id}/settings",
            post(save_collection),
        )
        .route(
            "/ord-manage/content-types/{id}/delete",
            get(confirm_delete_collection).post(delete_collection),
        )
        .route("/ord-manage/content-types/{id}/fields", post(add_field))
        .route(
            "/ord-manage/content-types/{id}/fields/{key}",
            get(field_settings).post(save_field),
        )
        .route(
            "/ord-manage/content-types/{id}/fields/{key}/delete",
            get(confirm_delete_field).post(delete_field),
        )
        .route(
            "/ord-manage/content-types/{id}/permalink",
            post(save_permalink),
        )
        .route("/ord-manage/content-types/{id}/entries", get(entries))
        .route("/ord-manage/content-types/{id}/columns", post(save_columns))
        .route(
            "/ord-manage/content-types/{id}/entries/status",
            post(bulk_entry_status),
        )
        .route(
            "/ord-manage/content-types/{id}/entries/purge",
            post(purge_entries),
        )
        .route(
            "/ord-manage/content-types/{id}/import",
            get(import_page).post(import_upload),
        )
        .route(
            "/ord-manage/content-types/{id}/import/run",
            post(import_run).route_layer(DefaultBodyLimit::max(1_048_576)),
        )
        .route(
            "/ord-manage/content-types/{id}/entries/new",
            get(new_entry).post(create_entry),
        )
        .route(
            "/ord-manage/content-types/{id}/entries/{entry_id}/edit",
            get(edit_entry).post(update_entry),
        )
        .route(
            "/ord-manage/content-types/{id}/entries/{entry_id}/delete",
            get(confirm_delete_entry).post(delete_entry),
        )
        .layer(DefaultBodyLimit::max(262144))
}

pub(super) async fn navigation(
    pool: &MySqlPool,
    workspace_id: u64,
) -> Result<Vec<(u64, String)>, sqlx::Error> {
    Ok(sidebar_navigation(pool, workspace_id)
        .await?
        .into_iter()
        .map(|(id, name, _)| (id, name))
        .collect())
}

pub(super) async fn sidebar_navigation(
    pool: &MySqlPool,
    workspace_id: u64,
) -> Result<Vec<(u64, String, String)>, sqlx::Error> {
    Ok(sqlx::query(&crate::db::sql(
        "SELECT id, name, icon FROM content_types WHERE workspace_id = ? ORDER BY name, id",
    ))
    .bind(workspace_id)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| (row.get("id"), row.get("name"), row.get("icon")))
    .collect())
}

struct Context {
    user: User,
    workspace_id: u64,
    site_title: String,
    domain: String,
    has_favicon: bool,
}

async fn context(state: &AppState, headers: &HeaderMap) -> Result<Context, Response> {
    let user = match super::me(State(state.clone()), headers.clone()).await {
        Ok(Json(user)) => user,
        Err(error) if error.0 == StatusCode::UNAUTHORIZED => {
            return Err(web::redirect(headers, "/ord-manage/login"));
        }
        Err(_) => return Err(StatusCode::INTERNAL_SERVER_ERROR.into_response()),
    };
    let site = workspaces::current_workspace(state, user.id)
        .await
        .ok_or_else(|| web::redirect(headers, "/ord-manage/workspaces"))?;
    Ok(Context {
        user,
        workspace_id: site.id,
        site_title: site.title,
        domain: site.domain,
        has_favicon: site.has_icon,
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
        r#"<main><section class="card w-full"><h1>Content types</h1><p class="message error" role="alert">{}</p><p><a href="/ord-manage/content-types">Back to content types</a></p></section></main>"#, web::escape(message)
    )))).into_response()
}

fn value<'a>(values: &'a Values, key: &str) -> &'a str {
    values.get(key).map(String::as_str).unwrap_or_default()
}

/// Valid `?status=` filter for the entries list — active entries are only ever
/// `published` or `draft`, and the Trash view already scopes on its own status.
fn status_filter(trash: bool, status: &str) -> &str {
    if !trash && matches!(status, "published" | "draft") {
        status
    } else {
        ""
    }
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
    let content = web::workspace_content_for_collection(
        state, &ctx.user, &token, title, title, body, selected,
    )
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

pub(super) fn valid_key(input: &str, separator: u8) -> bool {
    !input.is_empty()
        && input.len() <= 64
        && input.as_bytes()[0].is_ascii_lowercase()
        && input
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == separator)
}

pub(super) fn valid_label(input: &str, max: usize) -> bool {
    !input.is_empty() && input.chars().count() <= max && !input.chars().any(char::is_control)
}

pub(super) fn automatic_field_key(label: &str) -> String {
    let mut key = String::new();
    for c in label.chars() {
        if c.is_ascii_alphanumeric() {
            key.push(c.to_ascii_lowercase());
        } else if !key.is_empty() && !key.ends_with('_') {
            key.push('_');
        }
    }
    if key.is_empty() {
        key.push_str("field");
    } else if key.as_bytes()[0].is_ascii_digit() {
        key.insert_str(0, "field_");
    }
    key.truncate(64);
    key.trim_end_matches('_').to_owned()
}

fn collection_identity_error(name: &str, slug: &str) -> Option<&'static str> {
    if !valid_label(name, 100) {
        Some("Collection name must contain 1–100 characters without control characters.")
    } else if !valid_key(slug, b'-') {
        Some("Use a slug of 1–64 lowercase letters, numbers, or hyphens, starting with a letter.")
    } else {
        None
    }
}

fn collection_form(values: &Values, hidden: &str, error: Option<&str>) -> String {
    let name = web::escape(value(values, "name"));
    let slug = web::escape(value(values, "slug"));
    let description = web::escape(value(values, "description"));
    let pattern = web::escape(value(values, "permalink_pattern"));
    let icon_picker = super::icons::picker(value(values, "icon"));
    let error = error
        .map(|error| {
            format!(
                r#"<p class="message error" role="alert">{}</p>"#,
                web::escape(error)
            )
        })
        .unwrap_or_default();
    format!(
        r#"<section class="card w-full"><p class="eyebrow">CONTENT TYPES</p><h1>Add collection</h1><p class="intro">Create a collection such as Blog posts or Products. Define its fields next. It will appear in this workspace’s sidebar.</p>{error}<form method="post" action="/ord-manage/content-types/new" data-collection-form>{hidden}<label for="collection-name">Collection name</label><input id="collection-name" name="name" value="{name}" maxlength="100" placeholder="Blog posts" required><label for="collection-slug">Slug</label><input id="collection-slug" name="slug" value="{slug}" maxlength="64" pattern="[a-z][a-z0-9-]*" placeholder="blog-posts" required><p class="field-hint">Lowercase letters, numbers, and hyphens. Start with a letter.</p>{icon_picker}<label for="collection-permalink">Permalink pattern (optional)</label><input id="collection-permalink" name="permalink_pattern" value="{pattern}" maxlength="180" placeholder="/blog/{{slug}}"><p class="field-hint">Use a path ending in {{slug}}, such as /blog/{{slug}}. Leave empty to keep public pages disabled. Published entries become public when a pattern is enabled.</p><label for="collection-description">Description</label><textarea class="content-textarea" id="collection-description" name="description" maxlength="1000" rows="3">{description}</textarea><button class="primary" type="submit">Create collection</button></form><p class="alternate"><a href="/ord-manage/content-types">Back to content types</a></p><script src="/assets/content.js" defer></script></section>"#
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
    let icon = value(&values, "icon");
    let error = if let Some(error) = collection_identity_error(name, slug) {
        Some(error)
    } else if !super::icons::valid(icon) {
        Some("Choose an icon from the Hugeicons library or use the default.")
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
    let result = sqlx::query(&crate::db::sql("INSERT INTO content_types (workspace_id, name, slug, description, permalink_pattern, icon, created_at) VALUES (?, ?, ?, ?, ?, ?, UTC_TIMESTAMP())"))
        .bind(ctx.workspace_id).bind(name).bind(slug).bind(description).bind((!pattern.is_empty()).then_some(pattern)).bind(icon).execute(&state.pool).await;
    match result {
        Ok(result) => Ok(web::redirect(
            &headers,
            &format!("/ord-manage/content-types/{}", result.last_insert_id()),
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
    permalink_slash: bool,
    name: String,
    slug: String,
    description: String,
    theme: Option<String>,
    icon: String,
    list_columns: Vec<String>,
}

async fn load_collection(
    pool: &MySqlPool,
    workspace_id: u64,
    id: u64,
) -> Result<Collection, Response> {
    let row = database(sqlx::query(&crate::db::sql("SELECT id, name, slug, description, permalink_pattern, permalink_slash, theme, icon, COALESCE(CAST(list_columns AS CHAR), '[]') AS list_columns FROM content_types WHERE id = ? AND workspace_id = ?"))
        .bind(id).bind(workspace_id).fetch_optional(pool).await)?
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Collection not found in the active workspace."))?;
    Ok(Collection {
        id: row.get("id"),
        workspace_id,
        permalink_pattern: row.get("permalink_pattern"),
        permalink_slash: row.get::<i32, _>("permalink_slash") != 0,
        theme: row.get("theme"),
        name: row.get("name"),
        slug: row.get("slug"),
        description: row.get("description"),
        icon: row.get("icon"),
        list_columns: serde_json::from_str(row.get("list_columns")).unwrap_or_default(),
    })
}

async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(flags): Query<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let rows = database(sqlx::query(&crate::db::sql("SELECT t.id, t.name, t.description, t.icon, (SELECT COUNT(*) FROM content_entries e WHERE e.content_type_id = t.id AND e.status <> 'trash') AS entry_count FROM content_types t WHERE t.workspace_id = ? ORDER BY t.name, t.id"))
        .bind(ctx.workspace_id).fetch_all(&state.pool).await)?;
    let mut cards = String::new();
    for row in rows {
        let id: u64 = row.get("id");
        let name = web::escape(row.get::<&str, _>("name"));
        let description = web::escape(row.get::<&str, _>("description"));
        let count: i64 = row.get("entry_count");
        let description = if description.is_empty() {
            String::new()
        } else {
            format!(r#"<p class="collection-card-description">{description}</p>"#)
        };
        let entries = if count == 1 { "entry" } else { "entries" };
        let icon = super::icons::svg(row.get("icon"));
        cards.push_str(&format!(
            r#"<section class="card collection-card"><span class="collection-card-icon">{icon}</span><div class="collection-card-body"><h2>{name}</h2>{description}<span class="collection-card-meta">{count} {entries}</span></div><div class="collection-card-actions"><a class="collection-secondary-action" href="/ord-manage/content-types/{id}">Fields &amp; settings</a><a class="site-action" href="/ord-manage/content-types/{id}/entries">Manage entries</a><a class="collection-icon-delete" href="/ord-manage/content-types/{id}/delete" aria-label="Delete collection: {name}" title="Delete collection"><svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="M3 6h18M9 6V3h6v3M5 6l1 15h12l1-15M10 10v7M14 10v7"/></svg></a></div></section>"#
        ));
    }
    if cards.is_empty() {
        cards = r#"<section class="card collection-card collection-card-empty"><span class="collection-card-icon"><svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true"><path d="M4 7h16M4 12h16M4 17h10"/></svg></span><div class="collection-card-body"><h2>No collections yet</h2><p class="collection-card-description">Create a collection, define its fields, then start adding entries from the sidebar.</p></div></section>"#.into();
    }
    let message = if value(&flags, "deleted") == "1" {
        r#"<p class="mb-5 rounded-md border border-emerald-200 bg-emerald-50 px-4 py-3 text-base text-emerald-800" role="status">Collection and its entries deleted.</p>"#
    } else {
        ""
    };
    let body = format!(
        r#"<section class="dashboard"><div class="dashboard-heading"><div><p class="eyebrow">COLLECTION BUILDER</p><h1>Content types</h1><p class="intro">Collections and fields for this workspace.</p></div><a class="site-action" href="/ord-manage/content-types/new">+ Add collection</a></div>{message}<div class="grid gap-4">{cards}</div></section>"#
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

pub(super) struct Field {
    pub(super) label: String,
    pub(super) key: String,
    pub(super) kind: String,
    pub(super) required: bool,
    /// Plugin name when contributed by a plugin; empty for collection fields.
    pub(super) group: String,
    /// Tab name within the plugin's field section; empty for collection fields.
    pub(super) section: String,
    pub(super) hint: String,
    /// Editor preview kind declared by the plugin ("serp"); empty otherwise.
    pub(super) preview: String,
    /// Asset URLs declared by the plugin (`editor_assets`) to load on the
    /// entry editor; empty for collection fields.
    pub(super) editor_assets: Vec<String>,
    /// JSON config for `blocks` fields: custom block definitions.
    pub(super) config: String,
}

async fn fields<'a>(
    executor: impl sqlx::Executor<'a, Database = sqlx::MySql>,
    id: u64,
) -> Result<Vec<Field>, Response> {
    Ok(database(sqlx::query(&crate::db::sql("SELECT label, field_key, kind, COALESCE(CAST(config AS CHAR), '') AS config, is_required FROM content_fields WHERE content_type_id = ? ORDER BY id"))
        .bind(id).fetch_all(executor).await)?.into_iter().map(|row| Field {
            label: row.get("label"), key: row.get("field_key"), kind: row.get("kind"), required: row.get::<i8, _>("is_required") != 0,
            group: String::new(), section: String::new(), hint: String::new(), preview: String::new(),
            editor_assets: Vec::new(), config: row.get("config"),
        }).collect())
}

/// Collection fields plus fields contributed by active plugins.
async fn fields_with_plugins(
    pool: &MySqlPool,
    workspace_id: u64,
    id: u64,
) -> Result<Vec<Field>, Response> {
    let mut definitions = fields(pool, id).await?;
    definitions.extend(super::plugins::content_fields(pool, workspace_id).await);
    Ok(definitions)
}

async fn collection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(query): Query<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let notice = if value(&query, "deleted") == "1" {
        r#"<p class="message success" role="status">Field deleted.</p>"#
    } else {
        ""
    };
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let definitions = fields(&state.pool, id).await?;
    let field_count = definitions.len();
    let name = web::escape(&item.name);
    let slug = web::escape(&item.slug);
    let description = web::escape(&item.description);
    let theme_options = super::themes::installed();
    let collection_settings = collection_settings_form(&item, &hidden(&state, &headers, &ctx));
    let permalink_settings = permalink_form(&item, &hidden(&state, &headers, &ctx), &theme_options);
    let count: i64 = database(
        sqlx::query_scalar(&crate::db::sql(
            "SELECT COUNT(*) FROM content_entries WHERE content_type_id = ? AND status <> 'trash'",
        ))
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
        rows.push_str(&format!(
            r#"<li class="collection-field"><div class="collection-field-name"><strong>{label}</strong><code>{key}</code></div><span class="collection-field-kind">{kind}</span><span class="collection-field-required">{required}</span><a class="collection-icon-delete" href="/ord-manage/content-types/{id}/fields/{key}" aria-label="Field settings: {label}" title="Field settings"><svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6Z"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.01a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51h.01a1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.01a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z"/></svg></a></li>"#
        ));
    }
    if rows.is_empty() {
        let (heading, hint) = if count == 0 {
            (
                "Make room for your content",
                "Add your first custom field using the settings panel. Try a summary, a date, or a media upload.",
            )
        } else {
            (
                "Simple by design",
                "This collection uses the built-in title and status fields. Add custom fields any time from the settings panel.",
            )
        };
        rows = format!(
            r#"<li class="collection-fields-empty"><span class="collection-empty-icon"><svg viewBox="0 0 24 24" width="24" height="24" aria-hidden="true"><rect x="4" y="4" width="16" height="16" rx="3"/><path d="M8 9h8M8 15h4"/></svg></span><h3>{heading}</h3><p>{hint}</p></li>"#
        );
    }
    let builder = if definitions.len() < 32 {
        let hidden = hidden(&state, &headers, &ctx);
        let options = KINDS
            .iter()
            .map(|(key, label)| format!(r#"<option value="{key}">{label}</option>"#))
            .collect::<String>();
        format!(
            r#"<section class="card collection-settings-panel" aria-labelledby="add-field-heading">
<div class="collection-panel-heading"><span class="collection-panel-icon"><svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><rect x="3" y="3" width="18" height="18" rx="3"/><path d="M12 8v8M8 12h8"/></svg></span><div><h2 id="add-field-heading">Add field</h2><p>Build your content structure.</p></div></div>
<form method="post" action="/ord-manage/content-types/{id}/fields" data-field-builder>{hidden}
<div class="collection-form-field"><label for="field-label">Field label</label><input id="field-label" name="label" maxlength="100" placeholder="e.g. Cover image" required></div>
<div class="collection-form-field"><label for="field-key">Field key</label><input class="collection-code-input" id="field-key" name="key" maxlength="64" pattern="[a-z][a-z0-9_]*" placeholder="Generated from label" aria-describedby="field-key-hint"><p class="field-hint" id="field-key-hint">Generated automatically from the label. You can edit it if needed.</p></div>
<div class="collection-form-field"><label for="field-kind">Field type</label><select class="site-select" id="field-kind" name="kind">{options}</select></div>
<div class="collection-form-field" data-blocks-config hidden><label for="field-blocks-config">Block definitions</label><textarea class="content-textarea collection-code-input" id="field-blocks-config" name="blocks_config" rows="10" spellcheck="false" aria-describedby="field-blocks-config-hint"></textarea><p class="field-hint" id="field-blocks-config-hint">Optional JSON object with a <code>"blocks"</code> array of custom block types, e.g. <code>{{"blocks":[{{"type":"cta-banner","label":"CTA banner","fields":[{{"key":"heading","label":"Heading","kind":"text"}},{{"key":"links","label":"Links","kind":"repeater","fields":[{{"key":"label","label":"Label","kind":"text"}},{{"key":"url","label":"URL","kind":"url"}}]}}]}}]}}</code>. Field kinds: text, long_text, number, url, boolean, media, rich_text, repeater, link.</p></div>
<label class="content-checkbox collection-required-choice"><input type="checkbox" name="required" value="true"><span>Required field<small>An entry must include a value.</small></span></label>
<button class="primary" type="submit"><svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>Add field</button></form></section>"#
        )
    } else {
        format!(
            r#"<section class="card collection-settings-panel" aria-labelledby="add-field-heading"><div class="collection-panel-heading"><span class="collection-panel-icon"><svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><rect x="5" y="10" width="14" height="11" rx="2"/><path d="M8 10V7a4 4 0 0 1 8 0v3"/></svg></span><div><h2 id="add-field-heading">Field limit reached</h2><p>Your content stays consistent.</p></div></div><p class="collection-panel-note">This collection has reached the limit of 32 custom fields.</p></section>"#
        )
    };
    let body = format!(
        r#"<section class="collection-settings">
<header class="collection-settings-heading"><div><p class="eyebrow">COLLECTION SETTINGS</p><h1>{name}</h1><p class="content-description">{description}</p><div class="collection-meta"><code>{slug}</code><span>{count} entries</span></div></div><div class="collection-heading-actions"><a class="collection-secondary-action" href="/ord-manage/content-types/{id}/entries">Manage entries</a><a class="collection-secondary-action collection-danger" href="/ord-manage/content-types/{id}/delete">Delete</a><a class="site-action" href="/ord-manage/content-types/{id}/entries/new"><svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>Add entry</a></div></header>
{notice}<div class="collection-settings-layout"><section class="card collection-fields-card" aria-labelledby="collection-fields-heading"><div class="collection-fields-heading"><div><h2 id="collection-fields-heading">Custom fields <span class="collection-field-count">{field_count} / 32</span></h2><p>The building blocks of every entry in this collection.</p></div></div><div class="collection-built-in"><svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="m5 12 4 4L19 6"/></svg><p><strong>Title &amp; status are included.</strong> Add fields for everything else your content needs.</p></div><ul class="collection-field-list">{rows}</ul><p class="collection-fields-note">Fields can be added at any time, even after entries exist.</p></section><aside class="collection-settings-sidebar" aria-label="Collection settings">{collection_settings}{builder}{permalink_settings}</aside></div></section><script src="/assets/content.js" defer></script>"#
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

fn collection_settings_form(item: &Collection, hidden: &str) -> String {
    let id = item.id;
    let name = web::escape(&item.name);
    let slug = web::escape(&item.slug);
    let icon_picker = super::icons::picker(&item.icon);
    format!(
        r#"<section class="card collection-settings-panel" aria-labelledby="collection-details-heading">
<div class="collection-panel-heading"><span class="collection-panel-icon"><svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path d="m16 3 5 5-12 12-6 1 1-6Z"/><path d="m14 5 5 5"/></svg></span><div><h2 id="collection-details-heading">Collection details</h2><p>Rename this content type or change its template slug.</p></div></div>
<form method="post" action="/ord-manage/content-types/{id}/settings">{hidden}<div class="collection-form-field"><label for="collection-name">Collection name</label><input id="collection-name" name="name" value="{name}" maxlength="100" required></div>
<div class="collection-form-field"><label for="collection-slug">Collection slug</label><input class="collection-code-input" id="collection-slug" name="slug" value="{slug}" maxlength="64" pattern="[a-z][a-z0-9-]*" required aria-describedby="collection-slug-hint"><p class="field-hint" id="collection-slug-hint">Lowercase letters, numbers, and hyphens. Changing it also changes the <code>post-{slug}.html</code> filename and <code>collection:{slug}</code> loops used by themes.</p></div>
{icon_picker}<button class="primary" type="submit">Save collection</button></form></section>"#
    )
}

fn permalink_form(item: &Collection, hidden: &str, themes: &[(String, String)]) -> String {
    let id = item.id;
    let pattern = web::escape(item.permalink_pattern.as_deref().unwrap_or_default());
    let example = web::escape(&format!("/{}/{{slug}}", item.slug));
    let enabled = item.permalink_pattern.is_some();
    let status = if enabled { "Enabled" } else { "Not enabled" };
    let slash_checked = if item.permalink_slash { " checked" } else { "" };
    let preview = item
        .permalink_pattern
        .as_deref()
        .and_then(|pattern| permalinks::entry_url(pattern, "example-entry", item.permalink_slash))
        .map(|path| {
            format!(
                r#"<div class="collection-url-preview"><span>Saved URL example</span><code>{}</code></div>"#,
                web::escape(&path)
            )
        })
        .unwrap_or_default();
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
            r#"<div class="collection-form-field"><label for="permalink-theme">Theme</label><select class="site-select" id="permalink-theme" name="theme" aria-describedby="permalink-theme-hint"><option value="">Workspace theme</option>{options}</select><p class="field-hint" id="permalink-theme-hint">Use the workspace default or give this collection its own look.</p></div>"#
        )
    };
    format!(
        r#"<section class="card collection-settings-panel" aria-labelledby="permalinks-heading">
<div class="collection-panel-heading"><span class="collection-panel-icon"><svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path d="M10 13a5 5 0 0 0 7 .5l3-3a5 5 0 0 0-7-7l-1.7 1.7M14 11a5 5 0 0 0-7-.5l-3 3a5 5 0 0 0 7 7l1.7-1.7"/></svg></span><div><h2 id="permalinks-heading">Permalinks</h2><p>Decide where your content lives.</p></div></div>
<div class="collection-permalink-status" data-enabled="{enabled}"><span></span>Public pages <strong>{status}</strong></div>
<form method="post" action="/ord-manage/content-types/{id}/permalink">{hidden}<div class="collection-form-field"><label for="permalink-pattern">URL pattern</label><input class="collection-code-input" id="permalink-pattern" name="permalink_pattern" value="{pattern}" maxlength="180" placeholder="{example}" aria-describedby="permalink-pattern-hint"><p class="field-hint" id="permalink-pattern-hint">End with <code>{{slug}}</code>, e.g. <code>{example}</code> — or just <code>/{{slug}}</code> for pages at the site root. Leave blank to disable public pages.</p></div><div class="collection-form-field"><label class="content-checkbox" for="permalink-slash"><input id="permalink-slash" type="checkbox" name="permalink_slash" value="1"{slash_checked}> Use trailing slashes in URLs</label><p class="field-hint">Entry URLs end with a slash, such as <code>/blog/post/</code>. Other versions redirect to the canonical URL.</p></div>{preview}{theme_select}
<p class="collection-panel-note">Enabling public pages makes all Published entries public. Drafts stay private.</p>
<details class="collection-permalink-help"><summary>Before changing URLs</summary><p>Changing the pattern changes all entry URLs. Old URLs do not redirect. Domain URLs require a unique workspace domain pointing to this app; public preview links work without DNS changes.</p></details>
<button class="primary" type="submit">Save permalinks</button></form></section>"#
    )
}

async fn save_collection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let name = value(&values, "name").trim();
    let slug = value(&values, "slug").trim();
    if let Some(error) = collection_identity_error(name, slug) {
        return Err(failure(StatusCode::BAD_REQUEST, error));
    }
    let icon = values.get("icon").map(String::as_str).unwrap_or(&item.icon);
    if !super::icons::valid(icon) {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Choose an icon from the Hugeicons library or use the default.",
        ));
    }
    let result = sqlx::query(&crate::db::sql(
        "UPDATE content_types SET name = ?, slug = ?, icon = ? WHERE id = ? AND workspace_id = ?",
    ))
    .bind(name)
    .bind(slug)
    .bind(icon)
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
                "Another collection in this workspace already uses that slug.",
            ));
        }
        return Err(failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save the collection.",
        ));
    }
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/content-types/{id}"),
    ))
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
            "Use a path such as /blog/{slug} or /{slug} for root-level pages, ending with {slug}. Use lowercase letters, numbers, and single hyphens in path segments. Admin routes are reserved.",
        ));
    }
    let theme = match value(&values, "theme") {
        "" => None,
        slug if super::themes::installed()
            .iter()
            .any(|(installed, _)| installed == slug) =>
        {
            Some(slug.to_owned())
        }
        _ => {
            return Err(failure(StatusCode::BAD_REQUEST, "Choose a valid theme."));
        }
    };
    let result = sqlx::query(&crate::db::sql(
        "UPDATE content_types SET permalink_pattern = ?, permalink_slash = ?, theme = ? WHERE id = ? AND workspace_id = ?",
    ))
    .bind((!pattern.is_empty()).then_some(pattern))
    .bind(i32::from(!value(&values, "permalink_slash").is_empty()))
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
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/content-types/{id}"),
    ))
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
    let generated = automatic_field_key(label);
    let key = match value(&values, "key").trim() {
        "" => generated.as_str(),
        key => key,
    };
    let kind = value(&values, "kind");
    let config = if kind == "blocks" {
        let config = value(&values, "blocks_config").trim();
        if let Err(message) = parse_blocks_config(config) {
            return Err(failure(StatusCode::BAD_REQUEST, message));
        }
        config
    } else {
        ""
    };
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
        sqlx::query(&crate::db::sql(
            "SELECT id FROM content_types WHERE id = ? AND workspace_id = ? FOR UPDATE",
        ))
        .bind(id)
        .bind(ctx.workspace_id)
        .fetch_one(&mut *tx)
        .await,
    )?;
    let count: i64 = database(
        sqlx::query_scalar(&crate::db::sql(
            "SELECT COUNT(*) FROM content_fields WHERE content_type_id = ?",
        ))
        .bind(id)
        .fetch_one(&mut *tx)
        .await,
    )?;
    if count >= 32 {
        return Err(failure(
            StatusCode::CONFLICT,
            "This collection has reached the limit of 32 custom fields.",
        ));
    }
    let result = sqlx::query(&crate::db::sql("INSERT INTO content_fields (content_type_id, label, field_key, kind, config, is_required) VALUES (?, ?, ?, ?, ?, ?)"))
        .bind(id).bind(label).bind(key).bind(kind).bind((!config.is_empty()).then_some(config)).bind(value(&values, "required") == "true").execute(&mut *tx).await;
    if result.as_ref().err().is_some_and(|error| {
        error
            .as_database_error()
            .is_some_and(|error| error.is_unique_violation())
    }) {
        return Err(failure(
            StatusCode::CONFLICT,
            "A field with this key already exists. Choose a different label or edit the field key.",
        ));
    }
    database(result)?;
    database(tx.commit().await)?;
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/content-types/{id}"),
    ))
}

/// Settings for one collection field: label, required flag, and `blocks`
/// config. The field key and kind cannot change once created.
async fn field_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, key)): Path<(u64, String)>,
    Query(query): Query<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let Some(field) = fields(&state.pool, id)
        .await?
        .into_iter()
        .find(|f| f.key == key)
    else {
        return Err(failure(StatusCode::NOT_FOUND, "This field does not exist."));
    };
    let kind_label = KINDS
        .iter()
        .find(|(code, _)| *code == field.kind)
        .map_or("Unknown", |(_, label)| *label);
    let label = web::escape(&field.label);
    let escaped_key = web::escape(&field.key);
    let checked = if field.required { " checked" } else { "" };
    let notice = if value(&query, "saved") == "1" {
        r#"<p class="message success" role="status">Field saved.</p>"#
    } else {
        ""
    };
    let config_input = if field.kind == "blocks" {
        let config = web::escape(&field.config);
        format!(
            r#"<div class="collection-form-field" data-blocks-config><label for="field-blocks-config">Block definitions</label><textarea class="content-textarea collection-code-input" id="field-blocks-config" name="blocks_config" rows="12" spellcheck="false" aria-describedby="field-blocks-config-hint">{config}</textarea><p class="field-hint" id="field-blocks-config-hint">Optional JSON object with a <code>"blocks"</code> array of custom block types, e.g. <code>{{"blocks":[{{"type":"cta-banner","label":"CTA banner","fields":[{{"key":"heading","label":"Heading","kind":"text"}},{{"key":"links","label":"Links","kind":"repeater","fields":[{{"key":"label","label":"Label","kind":"text"}},{{"key":"url","label":"URL","kind":"url"}}]}}]}}]}}</code>. Field kinds: text, long_text, number, url, boolean, media, rich_text, repeater, link.</p></div>"#
        )
    } else {
        String::new()
    };
    let csrf = hidden(&state, &headers, &ctx);
    let name = web::escape(&item.name);
    let body = format!(
        r#"<section class="collection-settings"><header class="collection-settings-heading"><div><p class="eyebrow">FIELD SETTINGS</p><h1>{label}</h1><p class="content-description">{name} / <code>{escaped_key}</code> / {kind_label}</p></div><div class="collection-heading-actions"><a class="collection-secondary-action" href="/ord-manage/content-types/{id}">Back to collection</a><a class="collection-secondary-action collection-danger" href="/ord-manage/content-types/{id}/fields/{escaped_key}/delete">Delete field</a></div></header>
<section class="card collection-settings-panel" aria-labelledby="field-settings-heading"><div class="collection-panel-heading"><div><h2 id="field-settings-heading">Field settings</h2></div></div>{notice}
<form method="post" action="/ord-manage/content-types/{id}/fields/{escaped_key}">{csrf}
<div class="collection-form-field"><label for="field-label">Field label</label><input id="field-label" name="label" maxlength="100" value="{label}" required></div>
{config_input}
<label class="content-checkbox collection-required-choice"><input type="checkbox" name="required" value="true"{checked}><span>Required field<small>An entry must include a value.</small></span></label>
<button class="primary" type="submit">Save field</button></form></section><script src="/assets/content.js" defer></script></section>"#
    );
    Ok(page(
        &state,
        &headers,
        &ctx,
        "Field settings",
        &body,
        None,
        StatusCode::OK,
    )
    .await)
}

async fn save_field(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, key)): Path<(u64, String)>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    load_collection(&state.pool, ctx.workspace_id, id).await?;
    let Some(field) = fields(&state.pool, id)
        .await?
        .into_iter()
        .find(|f| f.key == key)
    else {
        return Err(failure(StatusCode::NOT_FOUND, "This field does not exist."));
    };
    let label = value(&values, "label").trim();
    if !valid_label(label, 100) || !matches!(value(&values, "required"), "" | "true") {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Provide a valid field label.",
        ));
    }
    let config = if field.kind == "blocks" {
        let config = value(&values, "blocks_config").trim();
        if let Err(message) = parse_blocks_config(config) {
            return Err(failure(StatusCode::BAD_REQUEST, message));
        }
        config
    } else {
        &field.config
    };
    database(
        sqlx::query(&crate::db::sql(
            "UPDATE content_fields SET label = ?, config = ?, is_required = ? WHERE content_type_id = ? AND field_key = ?",
        ))
        .bind(label)
        .bind((!config.is_empty()).then_some(config))
        .bind(value(&values, "required") == "true")
        .bind(id)
        .bind(&field.key)
        .execute(&state.pool)
        .await,
    )?;
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/content-types/{id}/fields/{key}?saved=1"),
    ))
}

async fn confirm_delete_field(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, key)): Path<(u64, String)>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let Some(field) = fields(&state.pool, id)
        .await?
        .into_iter()
        .find(|f| f.key == key)
    else {
        return Err(failure(StatusCode::NOT_FOUND, "This field does not exist."));
    };
    let label = web::escape(&field.label);
    let name = web::escape(&item.name);
    let body = format!(
        r#"<section class="w-full"><nav class="entry-breadcrumbs" aria-label="Breadcrumb"><ol><li><a href="/ord-manage/">Dashboard</a></li><li><a href="/ord-manage/content-types">Content types</a></li><li><a href="/ord-manage/content-types/{id}">{name}</a></li><li aria-current="page">Delete field</li></ol></nav><section class="card"><h1>Delete field?</h1><p class="intro">Permanently delete <strong>{label}</strong>? Entries in this collection lose the content saved in this field. This cannot be undone.</p><form method="post" action="/ord-manage/content-types/{id}/fields/{key}/delete">{hidden}<input type="hidden" name="confirm" value="delete"><div class="content-actions"><button class="entry-delete-confirm" type="submit">Delete permanently</button><a href="/ord-manage/content-types/{id}/fields/{key}">Cancel</a></div></form></section></section>"#,
        hidden = hidden(&state, &headers, &ctx),
    );
    Ok(page(
        &state,
        &headers,
        &ctx,
        "Delete field",
        &body,
        Some(id),
        StatusCode::OK,
    )
    .await)
}

async fn delete_field(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, key)): Path<(u64, String)>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    load_collection(&state.pool, ctx.workspace_id, id).await?;
    let Some(field) = fields(&state.pool, id)
        .await?
        .into_iter()
        .find(|f| f.key == key)
    else {
        return Err(failure(StatusCode::NOT_FOUND, "This field does not exist."));
    };
    if value(&values, "confirm") != "delete"
        || values
            .keys()
            .any(|key| !["csrf", "workspace_id", "confirm"].contains(&key.as_str()))
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Confirm deletion before deleting this field.",
        ));
    }
    let mut tx = database(state.pool.begin().await)?;
    let result = database(
        sqlx::query(&crate::db::sql(
            "DELETE FROM content_fields WHERE content_type_id = ? AND field_key = ?",
        ))
        .bind(id)
        .bind(&field.key)
        .execute(&mut *tx)
        .await,
    )?;
    if result.rows_affected() == 0 {
        return Err(failure(StatusCode::NOT_FOUND, "This field does not exist."));
    }
    database(
        sqlx::query(&crate::db::sql(
            "UPDATE content_entries SET data = JSON_REMOVE(data, ?) WHERE content_type_id = ?",
        ))
        .bind(format!("$.{}", field.key))
        .bind(id)
        .execute(&mut *tx)
        .await,
    )?;
    database(tx.commit().await)?;
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/content-types/{id}?deleted=1"),
    ))
}

async fn entries(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(flags): Query<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let definitions = fields(&state.pool, id).await?;
    let column_options: Vec<&Field> = definitions
        .iter()
        .filter(|field| !matches!(field.kind.as_str(), "blocks" | "rich_text"))
        .collect();
    let column_fields: Vec<&Field> = item
        .list_columns
        .iter()
        .filter_map(|key| column_options.iter().find(|field| &field.key == key))
        .copied()
        .collect();
    let trash = value(&flags, "view") == "trash";
    let search = value(&flags, "q").trim();
    if search.chars().count() > 100 || search.chars().any(char::is_control) {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Use a shorter title to search.",
        ));
    }
    let status_filter = status_filter(trash, value(&flags, "status"));
    let counts = database(sqlx::query(&crate::db::sql(
        "SELECT COUNT(CASE WHEN status <> 'trash' THEN 1 END) AS active_count, COUNT(CASE WHEN status = 'trash' THEN 1 END) AS trash_count FROM content_entries WHERE content_type_id = ?",
    )).bind(id).fetch_one(&state.pool).await)?;
    let active_count: i64 = counts.get("active_count");
    let trash_count: i64 = counts.get("trash_count");
    let rows = database(sqlx::query(&crate::db::sql("SELECT e.id, e.title, e.status, e.slug, e.hidden, CAST(e.data AS CHAR) AS data, DATE_FORMAT(e.updated_at, '%Y-%m-%d %H:%i:%s') AS updated, w.timezone, w.date_format, w.time_format, w.homepage_entry_id FROM content_entries e JOIN content_types t ON t.id = e.content_type_id JOIN workspaces w ON w.id = t.workspace_id WHERE t.id = ? AND w.id = ? AND w.owner_id = ? AND (e.status = 'trash') = ? AND (? = '' OR e.status = ?) AND (? = '' OR LOCATE(?, CONCAT(e.title, '\\n', IFNULL(e.slug, ''))) > 0) ORDER BY e.updated_at DESC, e.id DESC"))
        .bind(id).bind(ctx.workspace_id).bind(ctx.user.id).bind(trash).bind(status_filter).bind(status_filter).bind(search).bind(search).fetch_all(&state.pool).await)?;
    let result_count = rows.len();
    let mut cards = String::new();
    let mut restore_forms = String::new();
    for row in rows {
        let entry_id: u64 = row.get("id");
        let homepage: Option<u64> = row.get("homepage_entry_id");
        let is_homepage = !trash && homepage == Some(entry_id);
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
        let permalink = if is_homepage {
            "<code class=\"rounded bg-slate-50 px-2 py-0.5 align-middle text-sm font-normal text-slate-500 [overflow-wrap:anywhere]\">/</code>".to_owned()
        } else {
            item.permalink_pattern
                .as_deref()
                .zip(row.get::<Option<&str>, _>("slug"))
                .and_then(|(pattern, slug)| {
                    permalinks::entry_url(pattern, slug, item.permalink_slash)
                })
                .map(|path| {
                    format!(
                        "<code class=\"rounded bg-slate-50 px-2 py-0.5 align-middle text-sm font-normal text-slate-500 [overflow-wrap:anywhere]\">{}</code>",
                        web::escape(&path)
                    )
                })
                .unwrap_or_default()
        };
        let (status_label, status_classes) = if trash {
            ("In Trash", "bg-red-50 text-red-700")
        } else if status == "published" {
            ("Published", "bg-emerald-50 text-emerald-800")
        } else {
            ("Draft", "bg-slate-100 text-slate-600")
        };
        let homepage_badge = if is_homepage {
            r#"<span class="inline-flex items-center gap-1.5 rounded-full bg-brand/10 px-2.5 py-1 text-xs font-semibold text-brand"><svg class="size-3.5" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 10.5 12 3l9 7.5"/><path d="M5 9.5V21h14V9.5"/></svg>Homepage</span>"#
        } else {
            ""
        };
        let hidden_badge = if row.get::<i32, _>("hidden") != 0 {
            r#"<span class="inline-flex items-center gap-1.5 rounded-full bg-amber-50 px-2.5 py-1 text-xs font-semibold text-amber-800"><svg class="size-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M2 12s3.5-7 10-7c2 0 3.7.6 5.1 1.5M22 12s-3.5 7-10 7c-2 0-3.7-.6-5.1-1.5"/><path d="M3 3l18 18"/></svg>Hidden</span>"#
        } else {
            ""
        };
        let mut column_meta = String::new();
        if !column_fields.is_empty() {
            let data: serde_json::Value = row
                .get::<Option<&str>, _>("data")
                .and_then(|data| serde_json::from_str(data).ok())
                .unwrap_or_default();
            for field in &column_fields {
                let raw = data
                    .get(&field.key)
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                column_meta.push_str(&format!(
                    r#"<span class="inline-flex items-center gap-1.5 text-[13px] text-slate-500"><span class="font-bold text-slate-600">{}</span>{}</span>"#,
                    web::escape(&field.label),
                    entry_column_value(&field.kind, raw)
                ));
            }
        }
        let preview = entry_list_preview(&item, &status, row.get("slug"));
        let (entry_tag, entry_link) = if trash {
            ("div", String::new())
        } else {
            (
                "a",
                format!(r#" href="/ord-manage/content-types/{id}/entries/{entry_id}/edit""#),
            )
        };
        let actions = if trash {
            restore_forms.push_str(&format!(
                r#"<form id="restore-entry-{entry_id}" method="post" action="/ord-manage/content-types/{id}/entries/status" hidden>{hidden}<input type="hidden" name="status" value="restore"><input type="hidden" name="entry_{entry_id}" value="1"></form>"#,
                hidden = hidden(&state, &headers, &ctx),
            ));
            format!(
                r#"<button class="collection-secondary-action" type="submit" form="restore-entry-{entry_id}" aria-label="Restore entry: {title}">Restore</button>
<a class="inline-flex size-10 shrink-0 items-center justify-center rounded-md border border-red-100 text-red-700 transition-colors hover:bg-red-50 hover:text-red-800" href="/ord-manage/content-types/{id}/entries/{entry_id}/delete" aria-label="Delete entry permanently: {title}" title="Delete permanently"><svg class="size-5" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 6h18M9 6V3h6v3M5 6l1 15h12l1-15M10 10v7M14 10v7"/></svg></a>"#
            )
        } else {
            format!(
                r#"{preview}<a class="inline-flex h-10 items-center gap-2 rounded-md bg-brand/10 px-3 text-sm font-semibold text-brand no-underline transition-colors hover:bg-brand/15 hover:text-brand-dark" href="/ord-manage/content-types/{id}/entries/{entry_id}/edit"><svg class="size-4" viewBox="0 0 24 24" aria-hidden="true"><path d="m16 3 5 5-12 12-6 1 1-6Z"/><path d="m14 5 5 5"/></svg>Edit</a>
<a class="inline-flex size-10 shrink-0 items-center justify-center rounded-md border border-red-100 text-red-700 transition-colors hover:bg-red-50 hover:text-red-800" href="/ord-manage/content-types/{id}/entries/{entry_id}/delete" aria-label="Move entry to Trash: {title}" title="Move to Trash"><svg class="size-5" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 6h18M9 6V3h6v3M5 6l1 15h12l1-15M10 10v7M14 10v7"/></svg></a>"#
            )
        };
        cards.push_str(&format!(
            r#"<section class="flex flex-col gap-5 rounded-xl border border-slate-200 bg-white p-5 shadow-sm transition-colors hover:border-brand/40 sm:flex-row sm:items-center sm:gap-6 sm:p-6">
<label class="grid size-7 shrink-0 cursor-pointer place-items-center self-start rounded-md border border-slate-300 bg-white has-checked:border-brand has-checked:bg-brand has-focus-visible:ring-2 has-focus-visible:ring-brand sm:self-center" title="Select entry"><input class="peer sr-only" type="checkbox" name="entry_{entry_id}" value="1" data-entry-check aria-label="Select entry: {title}"><svg class="size-4 text-transparent peer-checked:text-white" viewBox="0 0 24 24" aria-hidden="true"><path d="m5 12 4 4L19 6"/></svg></label>
<{entry_tag} class="flex min-w-0 flex-1 items-center gap-4 text-[var(--ink)] no-underline hover:text-brand"{entry_link}>
<span class="hidden h-16 w-14 shrink-0 place-items-center rounded-xl bg-brand/10 text-brand sm:grid" aria-hidden="true"><svg class="size-7" viewBox="0 0 24 24"><path d="M14 3H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V9Z"/><path d="M14 3v6h6M8 13h8M8 17h5"/></svg></span>
<div class="min-w-0 flex-1"><h2 class="mb-2 text-[21px] leading-snug [overflow-wrap:anywhere]">{title} {permalink}</h2>
<div class="flex flex-wrap items-center gap-x-4 gap-y-2"><span class="inline-flex items-center gap-1.5 rounded-full px-2.5 py-1 text-xs font-semibold {status_classes}" data-status="{status}"><span class="size-1.5 rounded-full bg-current" aria-hidden="true"></span>{status_label}</span>{homepage_badge}{hidden_badge}{column_meta}
<span class="inline-flex items-center gap-1.5 text-[13px] text-slate-500"><svg class="size-4 shrink-0" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/></svg>Updated {updated}</span></div></div></{entry_tag}>
<div class="flex shrink-0 flex-wrap items-center gap-2 sm:ml-auto">{actions}</div></section>"#
        ));
    }
    let has_entries = !cards.is_empty();
    let view_query = if trash { "?view=trash" } else { "" };
    if !has_entries && (!search.is_empty() || !status_filter.is_empty()) {
        let heading = if search.is_empty() {
            "No entries match this filter".to_owned()
        } else {
            format!("No entries match &ldquo;{}&rdquo;", web::escape(search))
        };
        cards = format!(
            r#"<section class="card text-center"><h2>{heading}</h2><p class="text-slate-500">Try a different search term or filter, or <a class="font-semibold text-brand underline-offset-4 hover:underline" href="/ord-manage/content-types/{id}/entries{view_query}">show all entries</a>.</p></section>"#
        );
    } else if !has_entries && trash {
        cards = r#"<section class="card text-center"><h2>Trash is empty</h2><p class="text-slate-500">Entries you move to Trash will appear here. Restore them as drafts or delete them permanently.</p></section>"#.to_owned();
    } else if !has_entries {
        cards = format!(
            r##"<section class="grid grid-cols-1 items-center gap-5 rounded-xl border border-slate-200 bg-white bg-[radial-gradient(ellipse_at_top_left,#eeedfd_0,transparent_65%)] px-6 py-8 text-center shadow-sm min-[651px]:grid-cols-[144px_minmax(0,1fr)] min-[651px]:gap-8 min-[651px]:p-10 min-[651px]:text-left" aria-labelledby="empty-entries-title">
<div class="mx-auto w-28 text-brand min-[651px]:w-36" aria-hidden="true"><svg class="block h-auto w-full" viewBox="0 0 140 140"><circle cx="70" cy="70" r="62" fill="#eeedfd" stroke="none"/><rect x="30" y="22" width="72" height="92" rx="10" fill="#f8f7ff" stroke="#c9c5ee" transform="rotate(-10 66 68)"/><rect x="35" y="17" width="72" height="92" rx="10" fill="white"/><path d="M51 41h40M51 53h29M51 69h40M51 81h23" stroke-linecap="round"/><circle cx="105" cy="105" r="20" fill="#5955da" stroke="none"/><path d="M105 96v18M96 105h18" stroke="white" stroke-width="2.5" stroke-linecap="round"/><path d="m19 35 2-6 2 6 6 2-6 2-2 6-2-6-6-2Z" fill="#c9c5ee" stroke="none"/><circle cx="117" cy="28" r="4" fill="#b7b1eb" stroke="none"/></svg></div>
<div class="min-w-0"><h2 class="mb-2 text-[clamp(23px,2.2vw,30px)] leading-tight tracking-tight" id="empty-entries-title">No entries yet. Plenty of possibilities.</h2>
<p class="mb-5 text-base leading-relaxed text-slate-500">A quick thought, a big idea, or something worth sharing. Give your collection its first entry.</p>
<a class="inline-flex items-center gap-2 rounded-md bg-brand px-4 py-3 text-base font-semibold text-white no-underline transition-colors hover:bg-brand-dark hover:text-white" href="/ord-manage/content-types/{id}/entries/new"><svg class="size-5" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>Add first entry</a>
<span class="mt-3 block text-[13px] text-slate-500">New entries publish right away. Switch to Draft to keep one private.</span></div></section>"##
        );
    }
    let list = if has_entries {
        let actions = entry_bulk_actions(trash);
        format!(
            r#"<form method="post" action="/ord-manage/content-types/{id}/entries/status">{hidden}<div class="mb-4 flex flex-wrap items-center gap-3 rounded-lg border border-slate-200 bg-slate-50 px-4 py-3" data-entry-bulk><label class="flex cursor-pointer items-center gap-2 text-sm font-semibold"><input class="size-4 accent-brand" type="checkbox" data-entry-select-all>Select all</label><span class="text-sm text-slate-500" data-entry-bulk-count role="status" aria-live="polite"></span><div class="ml-auto flex flex-wrap items-center gap-2">{actions}</div></div><div class="grid gap-4">{cards}</div></form>{restore_forms}"#,
            hidden = hidden(&state, &headers, &ctx)
        )
    } else {
        cards
    };
    let name = web::escape(&item.name);
    let message = if let Ok(count) = value(&flags, "trashed").parse::<u64>() {
        let word = if count == 1 { "entry" } else { "entries" };
        format!(
            r#"<p class="mb-5 rounded-md border border-emerald-200 bg-emerald-50 px-4 py-3 text-base text-emerald-800" role="status">{count} {word} moved to Trash. <a href="/ord-manage/content-types/{id}/entries?view=trash">View Trash</a> to restore.</p>"#
        )
    } else if let Ok(count) = value(&flags, "restored").parse::<u64>() {
        let word = if count == 1 { "entry" } else { "entries" };
        format!(
            r#"<p class="mb-5 rounded-md border border-emerald-200 bg-emerald-50 px-4 py-3 text-base text-emerald-800" role="status">{count} {word} restored as drafts. <a href="/ord-manage/content-types/{id}/entries">View entries</a> to review and publish.</p>"#
        )
    } else if let Ok(count) = value(&flags, "purged").parse::<u64>() {
        let word = if count == 1 { "entry" } else { "entries" };
        format!(
            r#"<p class="mb-5 rounded-md border border-emerald-200 bg-emerald-50 px-4 py-3 text-base text-emerald-800" role="status">{count} {word} permanently deleted.</p>"#
        )
    } else if let Ok(count) = value(&flags, "updated").parse::<u64>() {
        let word = if count == 1 { "entry" } else { "entries" };
        format!(
            r#"<p class="mb-5 rounded-md border border-emerald-200 bg-emerald-50 px-4 py-3 text-base text-emerald-800" role="status">{count} {word} updated.</p>"#
        )
    } else if value(&flags, "columns") == "saved" {
        r#"<p class="mb-5 rounded-md border border-emerald-200 bg-emerald-50 px-4 py-3 text-base text-emerald-800" role="status">Columns updated.</p>"#.to_owned()
    } else {
        String::new()
    };
    let column_picker = if trash || column_options.is_empty() {
        String::new()
    } else {
        let mut options = String::new();
        for field in &column_options {
            let checked = if item.list_columns.contains(&field.key) {
                " checked"
            } else {
                ""
            };
            options.push_str(&format!(
                r#"<label class="entry-columns-option"><input class="size-4 shrink-0 accent-brand" type="checkbox" name="col_{}" value="1"{checked}><span class="min-w-0 flex-1 [overflow-wrap:anywhere]">{}</span></label>"#,
                field.key,
                web::escape(&field.label)
            ));
        }
        format!(
            r#"<details class="entry-columns"><summary class="inline-flex cursor-pointer select-none items-center gap-2 rounded-md border border-slate-200 px-4 py-3 text-sm font-semibold text-slate-600 transition-colors hover:border-slate-300 hover:text-slate-800"><svg class="size-4" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 5h18v14H3z"/><path d="M9 5v14M15 5v14"/></svg>Columns</summary><form class="entry-columns-panel" method="post" action="/ord-manage/content-types/{id}/columns">{}<p class="entry-columns-title">Fields shown on each entry</p>{options}<button class="primary mt-3 w-full text-sm" type="submit">Apply</button></form></details>"#,
            hidden(&state, &headers, &ctx)
        )
    };
    let active_current = if trash { "" } else { r#" aria-current="page""# };
    let trash_current = if trash { r#" aria-current="page""# } else { "" };
    let trash_note = if trash {
        r#"<p class="mb-5 text-sm text-slate-500">Trashed entries are not public. Restore them as drafts to keep their content, or delete them permanently — permanent deletion frees the URL and cannot be undone.</p>"#
    } else {
        ""
    };
    let view_input = if trash {
        r#"<input type="hidden" name="view" value="trash">"#
    } else {
        ""
    };
    let status_select = if trash {
        String::new()
    } else {
        let selected = |value: &str| {
            if status_filter == value {
                " selected"
            } else {
                ""
            }
        };
        format!(
            r#"<label class="sr-only" for="entry-status">Filter by status</label><select id="entry-status" class="h-11 w-full rounded-md border border-slate-200 bg-white px-3 text-sm sm:w-auto" name="status"><option value="">All statuses</option><option value="published"{}>Published</option><option value="draft"{}>Draft</option></select>"#,
            selected("published"),
            selected("draft")
        )
    };
    let search_form = format!(
        r#"<form class="mb-5 flex flex-wrap items-center gap-2" method="get" action="/ord-manage/content-types/{id}/entries" role="search">{view_input}<label class="sr-only" for="entry-search">Search entries</label><input id="entry-search" class="h-11 w-full min-w-0 flex-1 rounded-md border border-slate-200 bg-white px-3 text-sm sm:max-w-sm" type="search" name="q" value="{}" maxlength="100" placeholder="Search by title or slug" autocomplete="off">{status_select}<button class="inline-flex h-11 shrink-0 items-center gap-2 rounded-md border border-slate-200 bg-white px-4 text-sm font-semibold text-slate-600 transition-colors hover:border-slate-300 hover:text-slate-800" type="submit"><svg class="size-4" viewBox="0 0 24 24" aria-hidden="true"><circle cx="11" cy="11" r="7"/><path d="m20 20-4.5-4.5"/></svg>Search</button></form>"#,
        web::escape(search)
    );
    let search_note = if search.is_empty() && status_filter.is_empty() {
        String::new()
    } else {
        let word = if result_count == 1 {
            "entry"
        } else {
            "entries"
        };
        let mut found = format!("{result_count} {word} found");
        if !search.is_empty() {
            found.push_str(&format!(
                " for <strong>&ldquo;{}&rdquo;</strong>",
                web::escape(search)
            ));
        }
        if !status_filter.is_empty() {
            found.push_str(&format!(" with status <strong>{status_filter}</strong>"));
        }
        let clear = if status_filter.is_empty() {
            "Clear search"
        } else {
            "Clear filters"
        };
        format!(
            r#"<p class="mb-5 text-sm text-slate-500">{found}. <a class="font-semibold text-brand underline-offset-4 hover:underline" href="/ord-manage/content-types/{id}/entries{view_query}">{clear}</a></p>"#
        )
    };
    let body = format!(
        r#"<section class="w-full"><div class="mb-6 flex flex-col items-start justify-between gap-6 sm:flex-row"><div><p class="mb-2 text-xs font-bold tracking-[.12em] text-slate-500">COLLECTION ENTRIES</p><h1>{name}</h1><a class="text-sm font-semibold text-brand underline-offset-4 hover:underline" href="/ord-manage/content-types/{id}">Fields &amp; settings</a></div><div class="flex shrink-0 flex-wrap items-center gap-2">{column_picker}<a class="inline-flex items-center gap-2 rounded-md border border-slate-200 px-4 py-3 text-sm font-semibold text-slate-600 no-underline transition-colors hover:border-slate-300 hover:text-slate-800" href="/ord-manage/content-types/{id}/import"><svg class="size-4" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 16V3m-5 5 5-5 5 5M4 16v5h16v-5"/></svg>Import CSV</a><a class="inline-flex items-center gap-2 rounded-md bg-brand px-4 py-3 text-sm font-semibold text-white no-underline transition-colors hover:bg-brand-dark hover:text-white" href="/ord-manage/content-types/{id}/entries/new"><svg class="size-4" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>Add entry</a></div></div><nav class="forms-nav" aria-label="Entry views"><a href="/ord-manage/content-types/{id}/entries"{active_current}>All entries ({active_count})</a><a href="/ord-manage/content-types/{id}/entries?view=trash"{trash_current}>Trash ({trash_count})</a></nav>{message}{trash_note}{search_form}{search_note}{list}<script src="/assets/content.js" defer></script></section>"#
    );
    Ok(page(
        &state,
        &headers,
        &ctx,
        if trash { "Trash" } else { "Entries" },
        &body,
        Some(id),
        StatusCode::OK,
    )
    .await)
}

fn entry_bulk_actions(trash: bool) -> String {
    let actions: &[(&str, &str, &str)] = if trash {
        &[
            (
                "restore",
                "Restore selected",
                "border-slate-200 text-brand hover:bg-brand/5",
            ),
            (
                "purge",
                "Delete permanently",
                "border-red-100 text-red-700 hover:bg-red-50",
            ),
        ]
    } else {
        &[
            (
                "published",
                "Publish",
                "border-emerald-200 text-emerald-800 hover:bg-emerald-50",
            ),
            (
                "draft",
                "Set to draft",
                "border-slate-200 text-slate-600 hover:bg-slate-100",
            ),
            (
                "trash",
                "Move to Trash",
                "border-red-100 text-red-700 hover:bg-red-50",
            ),
        ]
    };
    actions.iter().map(|(value, label, colors)| format!(
        r#"<button class="inline-flex items-center gap-2 rounded-md border bg-white px-3 py-2 text-sm font-semibold transition-colors disabled:cursor-not-allowed disabled:opacity-50 {colors}" type="submit" name="status" value="{value}" data-entry-bulk-apply disabled>{label}</button>"#
    )).collect()
}

fn entry_list_preview(item: &Collection, status: &str, slug: Option<&str>) -> String {
    if status != "published" {
        return String::new();
    }
    item.permalink_pattern
        .as_deref()
        .zip(slug)
        .and_then(|(pattern, slug)| {
            permalinks::preview_path(item.workspace_id, pattern, slug, item.permalink_slash)
        })
        .map(|path| format!(
            r#"<a class="inline-flex h-10 items-center gap-2 rounded-md border border-slate-200 px-3 text-sm font-semibold text-brand no-underline transition-colors hover:bg-brand/5 hover:text-brand-dark" href="{}" target="_blank" rel="noopener noreferrer"><svg class="size-4" viewBox="0 0 24 24" aria-hidden="true"><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7S2 12 2 12Z"/><circle cx="12" cy="12" r="3"/></svg>Preview</a>"#,
            web::escape(&path)
        ))
        .unwrap_or_default()
}

/// Formats one entry field value for the entries overview meta row.
/// Returned text is already HTML-safe.
fn entry_column_value(kind: &str, raw: &str) -> String {
    const EMPTY: &str = r#"<span class="text-slate-300">&mdash;</span>"#;
    if raw.is_empty() {
        return EMPTY.to_owned();
    }
    let clipped = |text: &str| -> String {
        let mut text: String = text.chars().take(80).collect();
        if text.chars().count() == 80 {
            text.push('…');
        }
        web::escape(&text)
    };
    match kind {
        "boolean" => web::escape(if raw == "true" { "Yes" } else { "No" }),
        "media" if raw.starts_with("/uploads/") => format!(
            r#"<img class="size-8 rounded-md object-cover" src="{}" alt="" loading="lazy">"#,
            web::escape(raw)
        ),
        "media" => EMPTY.to_owned(),
        _ => clipped(raw),
    }
}

async fn save_columns(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    load_collection(&state.pool, ctx.workspace_id, id).await?;
    let definitions = fields(&state.pool, id).await?;
    let columns: Vec<String> = definitions
        .iter()
        .filter(|field| {
            !matches!(field.kind.as_str(), "blocks" | "rich_text")
                && value(&values, &format!("col_{}", field.key)) == "1"
        })
        .map(|field| field.key.clone())
        .collect();
    database(
        sqlx::query(&crate::db::sql(
            "UPDATE content_types SET list_columns = ? WHERE id = ? AND workspace_id = ?",
        ))
        .bind(serde_json::to_string(&columns).unwrap_or_else(|_| "[]".into()))
        .bind(id)
        .bind(ctx.workspace_id)
        .execute(&state.pool)
        .await,
    )?;
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/content-types/{id}/entries?columns=saved"),
    ))
}

async fn bulk_entry_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    if value(&values, "status") == "purge" {
        let ids = selected_entry_ids(&values)
            .map_err(|message| failure(StatusCode::BAD_REQUEST, message))?;
        return purge_confirmation(&state, &headers, &ctx, &item, &ids).await;
    }
    let (status, from_trash, feedback) = match value(&values, "status") {
        "published" => ("published", false, "updated"),
        "draft" => ("draft", false, "updated"),
        "trash" => ("trash", false, "trashed"),
        "restore" => ("draft", true, "restored"),
        _ => {
            return Err(failure(
                StatusCode::BAD_REQUEST,
                "Choose Publish, Set to draft, Move to Trash, Restore, or Delete permanently.",
            ));
        }
    };
    let ids =
        selected_entry_ids(&values).map_err(|message| failure(StatusCode::BAD_REQUEST, message))?;
    change_entry_status(&state.pool, ctx.workspace_id, id, &ids, status, from_trash).await?;
    let query = if from_trash { "view=trash&" } else { "" };
    Ok(web::redirect(
        &headers,
        &format!(
            "/ord-manage/content-types/{id}/entries?{query}{feedback}={}",
            ids.len()
        ),
    ))
}

fn selected_entry_ids(values: &Values) -> Result<Vec<u64>, &'static str> {
    let mut ids = Vec::new();
    for (key, value) in values {
        if ["csrf", "workspace_id", "status", "confirm"].contains(&key.as_str()) {
            continue;
        }
        let id = key
            .strip_prefix("entry_")
            .and_then(|id| id.parse::<u64>().ok())
            .filter(|id| *id > 0 && key == &format!("entry_{id}"))
            .filter(|_| value == "1")
            .ok_or("Invalid entry selection. Refresh and try again.")?;
        ids.push(id);
    }
    if ids.is_empty() {
        return Err("Select entries to update.");
    }
    ids.sort_unstable();
    Ok(ids)
}

async fn change_entry_status(
    pool: &MySqlPool,
    workspace_id: u64,
    collection_id: u64,
    ids: &[u64],
    status: &str,
    from_trash: bool,
) -> Result<(), Response> {
    let mut tx = database(pool.begin().await)?;
    database(
        sqlx::query(&crate::db::sql(
            "SELECT id FROM content_types WHERE id = ? AND workspace_id = ? FOR UPDATE",
        ))
        .bind(collection_id)
        .bind(workspace_id)
        .fetch_optional(&mut *tx)
        .await,
    )?
    .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Collection not found."))?;
    let placeholders = std::iter::repeat_n("?", ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let source = if from_trash {
        "status = 'trash'"
    } else {
        "status IN ('draft', 'published')"
    };
    let selection = format!("content_type_id = ? AND {source} AND id IN ({placeholders})");
    let sql = crate::db::sql(&format!(
        "SELECT COUNT(*) FROM content_entries WHERE {selection}"
    ));
    let mut query = sqlx::query_scalar::<_, i64>(&sql).bind(collection_id);
    for entry_id in ids {
        query = query.bind(entry_id);
    }
    if database(query.fetch_one(&mut *tx).await)? != ids.len() as i64 {
        return Err(failure(
            StatusCode::NOT_FOUND,
            "One or more entries are no longer available in this view. Refresh and try again.",
        ));
    }
    let sql = crate::db::sql(&format!(
        "UPDATE content_entries SET status = ?, updated_at = UTC_TIMESTAMP() WHERE {selection}"
    ));
    let mut query = sqlx::query(&sql).bind(status).bind(collection_id);
    for entry_id in ids {
        query = query.bind(entry_id);
    }
    database(query.execute(&mut *tx).await)?;
    database(tx.commit().await)?;
    Ok(())
}

async fn purge_confirmation(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &Context,
    item: &Collection,
    ids: &[u64],
) -> PageResult {
    let placeholders = std::iter::repeat_n("?", ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = crate::db::sql(&format!(
        "SELECT title FROM content_entries WHERE content_type_id = ? AND status = 'trash' AND id IN ({placeholders}) ORDER BY title, id"
    ));
    let mut query = sqlx::query_scalar::<_, String>(&sql).bind(item.id);
    for entry_id in ids {
        query = query.bind(entry_id);
    }
    let titles = database(query.fetch_all(&state.pool).await)?;
    if titles.len() != ids.len() {
        return Err(failure(
            StatusCode::NOT_FOUND,
            "One or more entries are no longer available in this view. Refresh and try again.",
        ));
    }
    let id = item.id;
    let name = web::escape(&item.name);
    let count = titles.len();
    let entries_word = if count == 1 { "entry" } else { "entries" };
    let shown = titles
        .iter()
        .take(20)
        .map(|title| format!("<li>{}</li>", web::escape(title)))
        .collect::<String>();
    let more = if titles.len() > 20 {
        format!("<li>and {} more</li>", titles.len() - 20)
    } else {
        String::new()
    };
    let inputs = ids
        .iter()
        .map(|entry_id| format!(r#"<input type="hidden" name="entry_{entry_id}" value="1">"#))
        .collect::<String>();
    let hidden = hidden(state, headers, ctx);
    let body = format!(
        r#"<section class="w-full"><nav class="entry-breadcrumbs" aria-label="Breadcrumb"><ol><li><a href="/ord-manage/">Dashboard</a></li><li><a href="/ord-manage/content-types/{id}/entries?view=trash">{name}</a></li><li aria-current="page">Delete permanently</li></ol></nav><section class="card"><h1>Delete {count} {entries_word} permanently?</h1><p class="intro">Permanently delete {count} {entries_word}? Their content and URLs are removed for good. This cannot be undone.</p><ul class="my-4 list-disc space-y-1 pl-6 text-slate-700">{shown}{more}</ul><form method="post" action="/ord-manage/content-types/{id}/entries/purge">{hidden}{inputs}<input type="hidden" name="confirm" value="delete"><div class="content-actions"><button class="entry-delete-confirm" type="submit">Delete permanently</button><a href="/ord-manage/content-types/{id}/entries?view=trash">Cancel</a></div></form></section></section>"#
    );
    Ok(page(
        state,
        headers,
        ctx,
        "Delete permanently",
        &body,
        Some(item.id),
        StatusCode::OK,
    )
    .await)
}

async fn purge_entries(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    load_collection(&state.pool, ctx.workspace_id, id).await?;
    if value(&values, "confirm") != "delete" {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Confirm deletion before deleting entries.",
        ));
    }
    let ids =
        selected_entry_ids(&values).map_err(|message| failure(StatusCode::BAD_REQUEST, message))?;
    delete_trash_entries(&state.pool, ctx.workspace_id, id, &ids).await?;
    Ok(web::redirect(
        &headers,
        &format!(
            "/ord-manage/content-types/{id}/entries?view=trash&purged={}",
            ids.len()
        ),
    ))
}

async fn delete_trash_entries(
    pool: &MySqlPool,
    workspace_id: u64,
    collection_id: u64,
    ids: &[u64],
) -> Result<(), Response> {
    let mut tx = database(pool.begin().await)?;
    database(
        sqlx::query(&crate::db::sql(
            "SELECT id FROM content_types WHERE id = ? AND workspace_id = ? FOR UPDATE",
        ))
        .bind(collection_id)
        .bind(workspace_id)
        .fetch_optional(&mut *tx)
        .await,
    )?
    .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Collection not found."))?;
    let placeholders = std::iter::repeat_n("?", ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let selection = format!("content_type_id = ? AND status = 'trash' AND id IN ({placeholders})");
    let sql = crate::db::sql(&format!(
        "SELECT COUNT(*) FROM content_entries WHERE {selection}"
    ));
    let mut query = sqlx::query_scalar::<_, i64>(&sql).bind(collection_id);
    for entry_id in ids {
        query = query.bind(entry_id);
    }
    if database(query.fetch_one(&mut *tx).await)? != ids.len() as i64 {
        return Err(failure(
            StatusCode::NOT_FOUND,
            "One or more entries are no longer available in this view. Refresh and try again.",
        ));
    }
    let sql = crate::db::sql(&format!("DELETE FROM content_entries WHERE {selection}"));
    let mut query = sqlx::query(&sql).bind(collection_id);
    for entry_id in ids {
        query = query.bind(entry_id);
    }
    database(query.execute(&mut *tx).await)?;
    database(tx.commit().await)?;
    Ok(())
}

pub(super) fn valid_date(value: &str) -> bool {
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

pub(super) async fn ai_schema(
    pool: &MySqlPool,
    workspace_id: u64,
    id: u64,
) -> Result<serde_json::Value, Response> {
    let item = load_collection(pool, workspace_id, id).await?;
    let definitions = fields_with_plugins(pool, workspace_id, id).await?;
    Ok(serde_json::json!({
        "name": item.name,
        "description": item.description,
        "fields": definitions.iter().map(|field| serde_json::json!({
            "key": field.key, "label": field.label, "kind": field.kind,
            "required": field.required, "config": field.config,
        })).collect::<Vec<_>>(),
    }))
}

pub(super) async fn ai_issues(
    pool: &MySqlPool,
    workspace_id: u64,
    id: u64,
    entries: &[Values],
) -> Result<Vec<String>, Response> {
    let item = load_collection(pool, workspace_id, id).await?;
    let definitions = fields_with_plugins(pool, workspace_id, id).await?;
    let mut issues = Vec::new();
    if entries.is_empty() {
        issues.push(
            "No businesses could be supported by the research evidence. Nothing to save.".into(),
        );
    }
    for (index, entry) in entries.iter().enumerate() {
        if let Err(error) = validate_entry(&definitions, entry, item.permalink_pattern.as_deref()) {
            issues.push(format!("Entry {}: {error}", index + 1));
        }
    }
    let existing = database(
        sqlx::query_scalar::<_, String>(&crate::db::sql(
            "SELECT title FROM content_entries WHERE content_type_id = ?",
        ))
        .bind(id)
        .fetch_all(pool)
        .await,
    )?;
    if ai_duplicate_titles(entries, &existing) {
        issues.push("Duplicate business/entry titles found in this batch or collection. Nothing will be saved. Research different businesses or check existing entries.".into());
    }
    Ok(issues)
}

fn ai_duplicate_titles(entries: &[Values], existing: &[String]) -> bool {
    let identity = |title: &str| {
        title
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let mut seen: std::collections::HashSet<String> =
        existing.iter().map(|title| identity(title)).collect();
    entries
        .iter()
        .any(|entry| !seen.insert(identity(value(entry, "title"))))
}

pub(super) async fn ai_save(
    pool: &MySqlPool,
    workspace_id: u64,
    id: u64,
    entries: &[Values],
) -> Result<(), Response> {
    save_drafts(pool, workspace_id, id, entries, None).await
}

// Keep links outside field data so normal edits and category renames preserve them.
const RELATION_TARGETS: &str =
    " FROM content_entries e JOIN content_types t ON t.id = e.content_type_id
    WHERE t.workspace_id = ? AND t.id <> ? AND e.status = 'published' AND e.hidden = 0
    AND t.permalink_pattern IS NOT NULL AND e.slug IS NOT NULL";

pub(super) async fn relation_options(
    pool: &MySqlPool,
    workspace_id: u64,
    collection_id: u64,
    mut selected: BTreeSet<u64>,
) -> Result<String, Response> {
    let rows = database(
        sqlx::query(&crate::db::sql(&format!(
            "SELECT t.id AS collection_id, t.name, e.id, e.title, e.slug {RELATION_TARGETS}
             ORDER BY (t.slug = 'categories') DESC, t.name, t.id, e.title, e.id"
        )))
        .bind(workspace_id)
        .bind(collection_id)
        .fetch_all(pool)
        .await,
    )?;
    let mut groups = Vec::<(u64, String, String, usize)>::new();
    for row in rows {
        let collection = row.get::<u64, _>("collection_id");
        if groups.last().is_none_or(|group| group.0 != collection) {
            groups.push((collection, web::escape(row.get("name")), String::new(), 0));
        }
        let (_, _, items, count) = groups.last_mut().unwrap();
        let id = row.get::<u64, _>("id");
        let checked = if selected.remove(&id) {
            *count += 1;
            " checked"
        } else {
            ""
        };
        items.push_str(&format!(
            r#"<label><input type="checkbox" name="link_target_{id}" value="1"{checked}><span>{} <small>({})</small></span></label>"#,
            web::escape(row.get("title")),
            web::escape(row.get("slug"))
        ));
    }
    let mut options = String::new();
    for (index, (_, name, items, count)) in groups.into_iter().enumerate() {
        let open = if count > 0 || index == 0 { " open" } else { "" };
        let badge = if count > 0 {
            format!(r#" <span class="relation-count">{count}</span>"#)
        } else {
            String::new()
        };
        options.push_str(&format!(
            r#"<details{open}><summary>{name}{badge}</summary><div class="relation-items">{items}</div></details>"#
        ));
    }
    // Preserve temporarily unavailable links on edit, but allow explicit removal.
    for id in selected {
        options.push_str(&format!(
            r#"<label><input type="checkbox" name="link_target_{id}" value="1" checked>Keep unavailable link #{id}</label>"#
        ));
    }
    Ok(options)
}

fn target_id(raw: &str) -> Result<u64, Response> {
    raw.parse::<u64>()
        .ok()
        .filter(|id| *id != 0 && id.to_string() == raw)
        .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "Ongeldige koppeling."))
}

// Each checkbox needs a distinct name because forms are decoded into a map.
// Also accept the single target submitted by an already-open legacy form.
pub(super) fn relation_ids(values: &Values) -> Result<BTreeSet<u64>, Response> {
    let mut ids = BTreeSet::new();
    let legacy = value(values, "relation_id");
    if !legacy.is_empty() {
        ids.insert(target_id(legacy)?);
    }
    for (key, flag) in values {
        if let Some(raw) = key.strip_prefix("link_target_") {
            if flag != "1" {
                return Err(failure(StatusCode::BAD_REQUEST, "Ongeldige koppeling."));
            }
            ids.insert(target_id(raw)?);
        }
    }
    Ok(ids)
}

async fn check_relations(
    connection: &mut sqlx::MySqlConnection,
    workspace_id: u64,
    collection_id: u64,
    targets: &BTreeSet<u64>,
) -> Result<(), Response> {
    if targets.is_empty() {
        return Ok(());
    }
    let placeholders = std::iter::repeat_n("?", targets.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = crate::db::sql(&format!(
        "SELECT e.id {RELATION_TARGETS} AND e.id IN ({placeholders}) LOCK IN SHARE MODE"
    ));
    let mut query = sqlx::query(&sql).bind(workspace_id).bind(collection_id);
    for target in targets {
        query = query.bind(*target);
    }
    let rows = database(query.fetch_all(connection).await)?;
    if rows.len() != targets.len() {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Kies alleen gepubliceerde, zichtbare pagina’s uit andere collecties in deze werkruimte.",
        ));
    }
    Ok(())
}

async fn link_entry(
    connection: &mut sqlx::MySqlConnection,
    entry_id: u64,
    targets: &BTreeSet<u64>,
) -> Result<(), Response> {
    if !targets.is_empty() {
        let mut query = sqlx::QueryBuilder::<sqlx::MySql>::new(crate::db::sql(
            "INSERT INTO content_entry_relations (entry_id, target_id) ",
        ));
        query.push_values(targets, |mut row, target| {
            row.push_bind(entry_id).push_bind(*target);
        });
        database(query.build().execute(connection).await)?;
    }
    Ok(())
}

async fn linked_targets<'a>(
    connection: impl sqlx::Executor<'a, Database = sqlx::MySql>,
    entry_id: u64,
) -> Result<BTreeSet<u64>, Response> {
    let ids = database(
        sqlx::query_scalar::<_, u64>(&crate::db::sql(
            "SELECT target_id FROM content_entry_relations WHERE entry_id = ?",
        ))
        .bind(entry_id)
        .fetch_all(connection)
        .await,
    )?;
    Ok(ids.into_iter().collect())
}

pub(super) struct ImportBatch<'a> {
    pub id: &'a str,
    pub user_id: u64,
    pub evidence: &'a [serde_json::Value],
    pub relations: BTreeSet<u64>,
}

pub(super) async fn business_import_save(
    pool: &MySqlPool,
    workspace_id: u64,
    id: u64,
    entries: &[Values],
    batch: ImportBatch<'_>,
) -> Result<(), Response> {
    if batch.evidence.len() != entries.len() {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Importbronnen passen niet bij de selectie.",
        ));
    }
    save_drafts(pool, workspace_id, id, entries, Some(batch)).await
}

async fn save_drafts(
    pool: &MySqlPool,
    workspace_id: u64,
    id: u64,
    entries: &[Values],
    import: Option<ImportBatch<'_>>,
) -> Result<(), Response> {
    let limit = if import.is_some() { 50 } else { 20 };
    if entries.is_empty() || entries.len() > limit {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            &format!("Selecteer 1–{limit} concepten."),
        ));
    }
    let mut tx = database(pool.begin().await)?;
    database(
        sqlx::query(&crate::db::sql(
            "SELECT id FROM content_types WHERE id = ? AND workspace_id = ? FOR UPDATE",
        ))
        .bind(id)
        .bind(workspace_id)
        .fetch_one(&mut *tx)
        .await,
    )?;
    if let Some(batch) = &import {
        let available = database(sqlx::query_scalar::<_, String>(&crate::db::sql("SELECT id FROM business_import_batches WHERE id = ? AND workspace_id = ? AND user_id = ? AND content_type_id = ? AND consumed = 0 AND created_at >= UTC_TIMESTAMP() - INTERVAL 1 DAY FOR UPDATE"))
            .bind(batch.id).bind(workspace_id).bind(batch.user_id).bind(id).fetch_optional(&mut *tx).await)?;
        if available.is_none() {
            return Err(failure(
                StatusCode::BAD_REQUEST,
                "Deze import is al opgeslagen, verlopen of hoort bij een andere werkruimte.",
            ));
        }
        check_relations(&mut tx, workspace_id, id, &batch.relations).await?;
    }
    let item = load_collection(pool, workspace_id, id).await?;
    let definitions = fields_with_plugins(pool, workspace_id, id).await?;
    let existing = database(
        sqlx::query_scalar::<_, String>(&crate::db::sql(
            "SELECT title FROM content_entries WHERE content_type_id = ? FOR UPDATE",
        ))
        .bind(id)
        .fetch_all(&mut *tx)
        .await,
    )?;
    if ai_duplicate_titles(entries, &existing) {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Duplicate titles found in this batch or collection. No entries were saved.",
        ));
    }
    let mut saved = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if value(entry, "status") != "draft" {
            return Err(failure(
                StatusCode::BAD_REQUEST,
                "AI entries must be saved as drafts.",
            ));
        }
        let data = validate_entry(&definitions, entry, item.permalink_pattern.as_deref())
            .map_err(|error| failure(StatusCode::BAD_REQUEST, &error))?;
        let payload = super::plugins::transform(
            pool,
            workspace_id,
            "content.before_save",
            serde_json::json!(data),
        )
        .await;
        let data: Values = serde_json::from_value(payload).map_err(|_| {
            failure(
                StatusCode::BAD_REQUEST,
                "A plugin returned invalid entry fields.",
            )
        })?;
        let mut checked = entry.clone();
        checked.extend(data.into_iter().map(|(key, value)| {
            let value = if value == "false"
                && definitions
                    .iter()
                    .any(|field| field.key == key && field.kind == "boolean")
            {
                String::new()
            } else {
                value
            };
            (format!("f_{key}"), value)
        }));
        let data = validate_entry(&definitions, &checked, item.permalink_pattern.as_deref())
            .map_err(|error| failure(StatusCode::BAD_REQUEST, &error))?;
        let base = permalinks::slugify(value(entry, "title"));
        let base = if item.permalink_pattern.as_deref() == Some("/{slug}")
            && permalinks::RESERVED_ROOT_SLUGS.contains(&base.as_str())
        {
            format!("{base}-entry")
        } else {
            base
        };
        let slug = database(permalinks::available_slug(&mut tx, id, &base).await)?;
        let data = serde_json::to_string(&data).map_err(|_| {
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not encode entries.",
            )
        })?;
        let entry_id = database(sqlx::query(&crate::db::sql("INSERT INTO content_entries (content_type_id, title, status, data, slug, created_at, updated_at) VALUES (?, ?, 'draft', ?, ?, UTC_TIMESTAMP(), UTC_TIMESTAMP())"))
            .bind(id).bind(value(entry, "title").trim()).bind(data).bind(&slug).execute(&mut *tx).await)?.last_insert_id();
        if let Some(batch) = &import {
            link_entry(&mut tx, entry_id, &batch.relations).await?;
            let evidence = &batch.evidence[index];
            let source_id = evidence["source_id"]
                .as_str()
                .filter(|value| value.len() <= 64)
                .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "Ongeldige importbron."))?;
            database(sqlx::query(&crate::db::sql("INSERT INTO business_import_sources (workspace_id, content_type_id, source_id, entry_id, evidence) VALUES (?, ?, ?, ?, ?)"))
                .bind(workspace_id).bind(id).bind(source_id).bind(entry_id).bind(evidence.to_string()).execute(&mut *tx).await)?;
        }
        saved.push(serde_json::json!({"id": entry_id, "title": value(entry, "title").trim(), "status": "draft", "slug": slug}));
    }
    if let Some(batch) = &import {
        let changed = database(sqlx::query(&crate::db::sql("UPDATE business_import_batches SET consumed = 1 WHERE id = ? AND workspace_id = ? AND user_id = ? AND consumed = 0"))
            .bind(batch.id).bind(workspace_id).bind(batch.user_id).execute(&mut *tx).await)?;
        if changed.rows_affected() != 1 {
            return Err(failure(
                StatusCode::CONFLICT,
                "Import is ondertussen gewijzigd. Niets opgeslagen.",
            ));
        }
    }
    database(tx.commit().await)?;
    for entry in saved {
        let _ = super::plugins::transform(pool, workspace_id, "content.after_save", entry).await;
    }
    Ok(())
}

fn validate_entry(
    definitions: &[Field],
    values: &Values,
    pattern: Option<&str>,
) -> Result<Values, String> {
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
    if pattern == Some("/{slug}") && permalinks::RESERVED_ROOT_SLUGS.contains(&slug) {
        return Err("This slug is reserved for system routes. Choose a different slug.".into());
    }
    if values.keys().any(|key| {
        ![
            "csrf",
            "workspace_id",
            "title",
            "status",
            "slug",
            "hidden",
            "relation_id",
            "template",
        ]
        .contains(&key.as_str())
            && !key.starts_with("link_target_")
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
        let input = if matches!(field.kind.as_str(), "long_text" | "rich_text") {
            input
        } else {
            input.trim()
        };
        let missing = if field.kind == "boolean" {
            input != "true"
        } else if field.kind == "rich_text" {
            ammonia::clean_text(input).trim().is_empty()
        } else if field.kind == "blocks" {
            serde_json::from_str::<Vec<serde_json::Value>>(input)
                .map(|blocks| blocks.is_empty())
                .unwrap_or(true)
        } else {
            input.trim().is_empty()
        };
        if field.required && missing {
            return Err(format!("{} is required.", field.label));
        }
        let defs = if field.kind == "blocks" {
            parse_blocks_config(&field.config).unwrap_or_default()
        } else {
            Vec::new()
        };
        let valid = valid_field_value(&field.kind, input, &defs);
        if !valid {
            return Err(format!(
                "{} has an invalid value or exceeds its length limit.",
                field.label
            ));
        }
        data.insert(
            field.key.clone(),
            field_stored_value(&field.kind, input, &defs),
        );
    }
    Ok(data)
}

#[derive(Clone, Copy)]
enum EntryFeedback<'a> {
    Saved,
    Error(&'a str),
}

fn favicon_url(ctx: &Context) -> String {
    if ctx.has_favicon {
        format!("/ord-manage/workspaces/{}/favicon", ctx.workspace_id)
    } else {
        String::new()
    }
}

/// Google-style search result preview for plugins declaring `preview = "serp"`.
/// Binds to the plugin's `seo_title` and `seo_description` fields by convention.
fn serp_preview(
    fields: &[&Field],
    values: &Values,
    site: (&str, &str, &str),
    pattern: Option<&str>,
    slash: bool,
) -> String {
    let input_id = |suffix: &str| -> String {
        fields
            .iter()
            .find(|field| field.key.ends_with(suffix))
            .map(|field| format!("f_{}", field.key))
            .unwrap_or_default()
    };
    let title_input = input_id("_seo_title");
    let desc_input = input_id("_seo_description");
    if title_input.is_empty() && desc_input.is_empty() {
        return String::new();
    }
    let title = {
        let meta = value(values, &title_input).trim();
        let entry = value(values, "title").trim();
        web::escape(if !meta.is_empty() {
            meta
        } else if !entry.is_empty() {
            entry
        } else {
            "Page title"
        })
    };
    let (desc, empty) = {
        let meta = value(values, &desc_input).trim();
        if meta.is_empty() {
            (
                "Add a meta description to control how this page appears in search results.".into(),
                true,
            )
        } else {
            (web::escape(meta), false)
        }
    };
    let empty = if empty { " serp-empty" } else { "" };
    let path = pattern
        .map(|pattern| {
            permalinks::entry_url(pattern, value(values, "slug"), slash)
                .unwrap_or_else(|| pattern.to_owned())
        })
        .unwrap_or_else(|| "/".into());
    let crumbs: Vec<String> = path
        .split('/')
        .filter(|part| !part.is_empty())
        .map(|part| format!(" &rsaquo; {}", web::escape(part)))
        .collect();
    let site_title = if site.0.trim().is_empty() {
        "Your site".into()
    } else {
        web::escape(site.0)
    };
    let icon = if site.2.is_empty() {
        r#"<svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3c2.5 2.6 3.9 5.7 3.9 9s-1.4 6.4-3.9 9c-2.5-2.6-3.9-5.7-3.9-9s1.4-6.4 3.9-9Z"/></svg>"#.to_owned()
    } else {
        format!(r#"<img src="{}" alt="">"#, web::escape(site.2))
    };
    format!(
        r#"<div class="serp-preview" data-serp-preview data-title-input="{title_input}" data-desc-input="{desc_input}" data-url-pattern="{}" data-domain="{}"><p class="eyebrow">SEARCH RESULT PREVIEW</p><div class="serp-result"><div class="serp-site"><span class="serp-favicon">{icon}</span><span class="serp-site-meta"><span class="serp-site-name">{site_title}</span><span class="serp-url"><span data-serp-domain>https://{}</span><span data-serp-path>{}</span></span></span><span class="serp-more"><svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><circle cx="12" cy="5" r="1.8"/><circle cx="12" cy="12" r="1.8"/><circle cx="12" cy="19" r="1.8"/></svg></span></div><p class="serp-title" data-serp-title>{title}</p><p class="serp-desc{empty}" data-serp-desc>{desc}</p></div></div>"#,
        web::escape(pattern.unwrap_or_default()),
        web::escape(site.1),
        web::escape(site.1),
        crumbs.join(""),
    )
}

/// Facebook/WhatsApp and X link-card preview for plugins declaring
/// `preview = "social"`. Binds to the plugin's `og_title`, `og_description`
/// and `og_image` fields by convention, falling back to `seo_title` and
/// `seo_description`, then the entry's first media field.
fn social_preview(
    fields: &[&Field],
    values: &Values,
    site: (&str, &str, &str),
    featured_input: &str,
) -> String {
    let input_id = |suffix: &str| -> String {
        fields
            .iter()
            .find(|field| field.key.ends_with(suffix))
            .map(|field| format!("f_{}", field.key))
            .unwrap_or_default()
    };
    let title_input = input_id("_og_title");
    let desc_input = input_id("_og_description");
    let image_input = input_id("_og_image");
    if title_input.is_empty() && desc_input.is_empty() && image_input.is_empty() {
        return String::new();
    }
    let title_fallback = input_id("_seo_title");
    let desc_fallback = input_id("_seo_description");
    let pick = |ids: &[&str]| -> &str {
        ids.iter()
            .map(|id| value(values, id).trim())
            .find(|text| !text.is_empty())
            .unwrap_or_default()
    };
    let title = {
        let found = pick(&[&title_input, &title_fallback, "title"]);
        web::escape(if found.is_empty() {
            "Page title"
        } else {
            found
        })
    };
    let (desc, empty) = {
        let found = pick(&[&desc_input, &desc_fallback]);
        if found.is_empty() {
            ("Add a social or meta description.".into(), true)
        } else {
            (web::escape(found), false)
        }
    };
    let empty = if empty { " serp-empty" } else { "" };
    let image = pick(&[&image_input, featured_input]);
    let image = if image.is_empty() {
        String::new()
    } else {
        format!(r#"<img src="{}" alt="">"#, web::escape(image))
    };
    let card = |class: &str, label: &str| -> String {
        format!(
            r#"<figure class="social-card {class}"><figcaption>{label}</figcaption><div class="social-card-frame"><div class="social-card-img" data-social-img>{image}</div><div class="social-card-text"><span class="social-card-domain" data-social-domain>{}</span><span class="social-card-title" data-social-title>{title}</span><span class="social-card-desc{empty}" data-social-desc>{desc}</span></div></div></figure>"#,
            web::escape(site.1)
        )
    };
    format!(
        r#"<div class="social-preview" data-social-preview data-title-input="{title_input}" data-title-fallback="{title_fallback}" data-desc-input="{desc_input}" data-desc-fallback="{desc_fallback}" data-image-input="{image_input}" data-image-fallback="{featured_input}" data-domain="{}"><p class="eyebrow">SOCIAL SHARE PREVIEW</p><div class="social-preview-grid">{}{}</div></div>"#,
        web::escape(site.1),
        card("social-fb", "Facebook / WhatsApp"),
        card("social-x", "X (Twitter)"),
    )
}

fn entry_form(
    item: &Collection,
    definitions: &[Field],
    values: &Values,
    hidden: &str,
    entry_id: Option<u64>,
    feedback: Option<EntryFeedback<'_>>,
    (relation, links): (&str, &str),
    media: &[(String, String)],
    site: (&str, &str, &str),
    templates: &[String],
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
            permalinks::entry_url(pattern, value(values, "slug"), item.permalink_slash)
                .unwrap_or_else(|| pattern.to_owned())
        })
        .unwrap_or_else(|| "Not configured".into());
    let path = web::escape(&path);
    let path = if entry_id.is_some() && error.is_none() && value(values, "status") == "published" {
        item.permalink_pattern.as_deref().and_then(|pattern| permalinks::preview_path(item.workspace_id, pattern, value(values, "slug"), item.permalink_slash))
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
        || format!("/ord-manage/content-types/{id}/entries/new"),
        |entry| format!("/ord-manage/content-types/{id}/entries/{entry}/edit"),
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
    let delete_link = entry_id.map(|entry_id| format!(r#"<a class="entry-delete" href="/ord-manage/content-types/{id}/entries/{entry_id}/delete">Move to Trash</a>"#)).unwrap_or_default();
    let render_inputs = |fields: &[&Field]| -> String {
        let mut html = String::new();
        for field in fields {
            let key = format!("f_{}", field.key);
            html.push_str(&field_input(
                &key,
                &field.label,
                &field.kind,
                value(values, &key),
                field.required,
                media,
                &parse_blocks_config(&field.config).unwrap_or_default(),
            ));
            if !field.hint.is_empty() {
                html.push_str(&format!(
                    r#"<p class="field-hint">{}</p>"#,
                    web::escape(&field.hint)
                ));
            }
        }
        html
    };
    let mut inputs = String::new();
    let main_fields: Vec<&Field> = definitions
        .iter()
        .filter(|field| field.group.is_empty())
        .collect();
    inputs.push_str(&render_inputs(&main_fields));
    // Plugin-contributed fields: one card per plugin, tabbed by manifest section.
    let featured_input = main_fields
        .iter()
        .find(|field| field.kind == "media")
        .map(|field| format!("f_{}", field.key))
        .unwrap_or_default();
    let mut plugin_cards = String::new();
    let mut groups: Vec<&str> = Vec::new();
    for field in definitions.iter().filter(|field| !field.group.is_empty()) {
        if !groups.contains(&field.group.as_str()) {
            groups.push(&field.group);
        }
    }
    for (card_index, group) in groups.iter().enumerate() {
        let fields: Vec<&Field> = definitions
            .iter()
            .filter(|field| field.group == *group)
            .collect();
        let mut sections: Vec<&str> = Vec::new();
        for field in &fields {
            if !sections.contains(&field.section.as_str()) {
                sections.push(&field.section);
            }
        }
        sections.truncate(5);
        let has_preview = |kind: &str| {
            fields
                .iter()
                .any(|field| field.preview.split_whitespace().any(|k| k == kind))
        };
        let is_social_field = |field: &&Field| {
            ["_og_title", "_og_description", "_og_image"]
                .iter()
                .any(|suffix| field.key.ends_with(suffix))
        };
        let mut social_done = false;
        let mut social = |section_fields: &[&Field]| -> String {
            if social_done || !has_preview("social") || !section_fields.iter().any(is_social_field)
            {
                return String::new();
            }
            social_done = true;
            social_preview(&fields, values, site, &featured_input)
        };
        let body = if sections.len() == 1 && sections[0].is_empty() {
            format!("{}{}", social(&fields), render_inputs(&fields))
        } else {
            let radio = format!("plugin-tabs-{card_index}");
            let mut radios = String::new();
            let mut bar = String::new();
            let mut panels = String::new();
            for (i, section) in sections.iter().enumerate() {
                let tab = if section.is_empty() {
                    "General"
                } else {
                    section
                };
                radios.push_str(&format!(
                    r#"<input class="sr-only" type="radio" name="{radio}" id="{radio}-{i}" form="_plugin-tabs"{}>"#,
                    if i == 0 { " checked" } else { "" }
                ));
                bar.push_str(&format!(
                    r#"<label for="{radio}-{i}" role="tab">{}</label>"#,
                    web::escape(tab)
                ));
                let section_fields: Vec<&Field> = fields
                    .iter()
                    .filter(|field| field.section == *section)
                    .copied()
                    .collect();
                panels.push_str(&format!(
                    r#"<section class="plugin-tab-panel">{}{}</section>"#,
                    social(&section_fields),
                    render_inputs(&section_fields)
                ));
            }
            format!(
                r#"<div class="plugin-tabs">{radios}<div class="plugin-tab-bar" role="tablist">{bar}</div>{panels}</div>"#
            )
        };
        let preview = if has_preview("serp") {
            serp_preview(
                &fields,
                values,
                site,
                item.permalink_pattern.as_deref(),
                item.permalink_slash,
            )
        } else {
            String::new()
        };
        let mut assets: Vec<&str> = Vec::new();
        for field in &fields {
            for asset in &field.editor_assets {
                if !assets.contains(&asset.as_str()) {
                    assets.push(asset);
                }
            }
        }
        let tags = assets
            .iter()
            .map(|asset| {
                if asset.ends_with(".css") {
                    format!(r#"<link rel="stylesheet" href="{asset}">"#)
                } else {
                    format!(r#"<script src="{asset}" defer></script>"#)
                }
            })
            .collect::<String>();
        let group = web::escape(group);
        plugin_cards.push_str(&format!(
            r#"{tags}<details class="card plugin-fields" open><summary class="plugin-fields-summary"><span class="plugin-fields-heading"><span class="eyebrow">PLUGIN</span><h2>{group}</h2></span><svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg></summary><div class="plugin-fields-body">{preview}{body}</div></details>"#
        ));
    }
    let is_published = value(values, "status") == "published";
    let published = if is_published { " checked" } else { "" };
    let draft = if is_published { "" } else { " checked" };
    let hide_option = if item.permalink_pattern.is_some() {
        let hidden_checked = if value(values, "hidden") == "1" {
            " checked"
        } else {
            ""
        };
        format!(
            r#"<label class="content-checkbox mt-4" for="entry-hidden"><input id="entry-hidden" type="checkbox" name="hidden" value="1"{hidden_checked}> Hide permalink</label><p class="field-hint">The public page returns a 404 while the entry stays published — it is also removed from listings, menus and the sitemap.</p>"#
        )
    } else {
        String::new()
    };
    let template_option = if item.permalink_pattern.is_some() && !templates.is_empty() {
        let current = value(values, "template");
        let prefix = format!("{}-", item.slug);
        let mut options = String::new();
        for key in templates {
            let selected = if current == *key { " selected" } else { "" };
            options.push_str(&format!(
                r#"<option value="{}"{selected}>{}</option>"#,
                web::escape(key),
                web::escape(key.strip_prefix(&prefix).unwrap_or(key))
            ));
        }
        // Keep a selection whose file was renamed or removed visible instead of
        // silently reverting to the default template.
        if !current.is_empty() && !templates.iter().any(|key| key == current) {
            options.push_str(&format!(
                r#"<option value="{}" selected>{} (missing)</option>"#,
                web::escape(current),
                web::escape(current.strip_prefix(&prefix).unwrap_or(current))
            ));
        }
        format!(
            r#"<label class="mt-4" for="entry-template">Template</label><select class="site-select" id="entry-template" name="template"><option value="">Default</option>{options}</select><p class="field-hint">Templates come from <code>post-{}-*.html</code> files in the active theme.</p>"#,
            web::escape(&item.slug)
        )
    } else {
        String::new()
    };
    let mut html = format!(
        r#"<section class="entry-editor w-full"><nav class="entry-breadcrumbs" aria-label="Breadcrumb"><ol><li><a href="/ord-manage/">Dashboard</a></li><li><a href="/ord-manage/content-types/{id}/entries">{name}</a></li><li aria-current="page">{heading}</li></ol></nav>{message}<form class="entry-editor-layout" method="post" action="{action}">{hidden}<div class="entry-editor-main"><section class="card"><p class="eyebrow">{name}</p><h1>{heading}</h1><label for="entry-title">Entry title</label><input id="entry-title" name="title" value="{title}" maxlength="120" required><div class="entry-permalink"><span class="field-hint">Permalink</span>{path}<details id="permalink-editor" class="entry-permalink-editor"{expanded}><summary aria-label="Edit permalink" title="Edit permalink"><svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path d="m16 3 5 5-12 12-6 1 1-6Z"/><path d="m14 5 5 5"/></svg></summary><label class="sr-only" for="entry-slug">Entry slug</label><div class="entry-permalink-input"><span>{prefix}</span><input id="entry-slug" name="slug" value="{slug}" maxlength="120" pattern="[a-z0-9]+(-[a-z0-9]+)*" placeholder="generated-from-title" title="Changing a saved slug changes its public URL."></div></details></div>{inputs}</section>{plugin_cards}</div><aside class="entry-publish card" aria-labelledby="publishing-heading"><h2 id="publishing-heading">Publishing</h2><fieldset class="entry-status"><legend>Status</legend><div class="entry-status-options"><label class="entry-status-choice" data-status="draft"><input class="sr-only" type="radio" name="status" value="draft"{draft}><svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M8 12h8"/></svg><span>Draft</span></label><label class="entry-status-choice" data-status="published"><input class="sr-only" type="radio" name="status" value="published"{published}><svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="m8 12 3 3 5-6"/></svg><span>Published</span></label></div></fieldset><p class="field-hint">Published entries are public only when the collection has a permalink pattern enabled.</p>{template_option}{hide_option}{relation}<button class="primary" type="submit">Save</button>{links}{delete_link}</aside></form></section>"#
    );
    if definitions
        .iter()
        .any(|field| matches!(field.kind.as_str(), "media" | "blocks"))
    {
        html.push_str(media_picker_dialog());
    }
    if definitions
        .iter()
        .any(|field| matches!(field.kind.as_str(), "media" | "rich_text" | "blocks"))
    {
        html.push_str(r#"<script src="/assets/content.js" defer></script>"#);
    }
    html
}

pub(super) fn field_input(
    key: &str,
    label: &str,
    kind: &str,
    raw: &str,
    required_field: bool,
    media: &[(String, String)],
    defs: &[BlockDef],
) -> String {
    let input = web::escape(raw);
    let label = web::escape(label);
    let required = if required_field { " required" } else { "" };
    let hint = if required_field {
        "Required"
    } else {
        "Optional"
    };
    match kind {
        "boolean" => format!(
            r#"<label class="content-checkbox" for="{key}"><input id="{key}" type="checkbox" name="{key}" value="true"{}{required}> {label} ({hint})</label>"#,
            if input == "true" { " checked" } else { "" }
        ),
        "long_text" => format!(
            r#"<label for="{key}">{label} ({hint})</label><textarea class="content-textarea" id="{key}" name="{key}" maxlength="10000" rows="8"{required}>{input}</textarea>"#
        ),
        "rich_text" => format!(
            r#"<p class="content-media-label" id="{key}-label">{label} <span>{hint}</span></p>{editor}<p class="field-hint">Formatting is saved as content HTML and rendered on the public page.</p>"#,
            editor = rich_editor(
                &format!(r#"<input type="hidden" id="{key}" name="{key}" value="{input}">"#),
                &format!(r#" aria-labelledby="{key}-label""#),
            ),
        ),
        "blocks" => format!(
            r#"<p class="content-media-label" id="{key}-label">{label} <span>{hint}</span></p><div class="content-blocks" data-content-blocks role="group" aria-labelledby="{key}-label"><input type="hidden" id="{key}" name="{key}" value="{input}" data-content-blocks-value><div class="content-blocks-list" data-content-blocks-list></div><div class="content-blocks-add"><button type="button" class="secondary content-blocks-add-button" data-blocks-toggle aria-expanded="false"><svg viewBox="0 0 24 24" width="15" height="15" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>Add block</button><div class="content-blocks-menu" role="menu" hidden>{buttons}</div></div>{templates}<p class="field-hint">Build flexible layouts from ordered blocks. Your theme can style each block with a <code>blocks/&lt;type&gt;.html</code> template.</p></div>"#,
            buttons = block_add_buttons(defs),
            templates = block_templates(
                &rich_editor(r#"<input type="hidden" data-block-field="html">"#, ""),
                defs,
            ),
        ),
        "media" => {
            let selected = if raw.is_empty() { " hidden" } else { "" };
            let filename = web::escape(
                media
                    .iter()
                    .find(|(url, _)| url == raw)
                    .map(|(_, name)| name.as_str())
                    .unwrap_or_else(|| raw.rsplit('/').next().unwrap_or_default()),
            );
            let preview = raw
                .strip_prefix("/uploads/")
                .and_then(|path| path.split_once('/'))
                .filter(|(key, filename)| {
                    key.len() == 64
                        && key.bytes().all(|c| c.is_ascii_hexdigit())
                        && filename.rsplit_once('.').is_some_and(|(_, extension)| {
                            matches!(extension, "png" | "jpg" | "jpeg" | "webp" | "gif" | "avif")
                        })
                })
                .map(|(key, _)| format!(r#"src="/uploads/{key}/thumbnail""#))
                .unwrap_or_else(|| "hidden".into());
            format!(
                r#"<p class="content-media-label" id="{key}-label">{label} <span>{hint}</span></p><div class="content-media-field" data-content-media data-max-bytes="{max_file}" data-required="{is_required}" role="group" aria-labelledby="{key}-label">
<input type="hidden" id="{key}" name="{key}" value="{input}" data-content-media-value>
<div class="content-media-selection" data-content-media-selection{selected}><img class="content-media-preview" data-content-media-preview {preview} alt=""><span class="content-media-file-icon" data-content-media-icon><svg viewBox="0 0 24 24" width="24" height="24" aria-hidden="true"><path d="M14 3H5v18h14V8ZM14 3v6h5M8 14h8M8 17h5"/></svg></span><div><strong data-content-media-name>{filename}</strong><span>Selected media</span></div><button class="content-media-remove" type="button" data-content-media-remove hidden aria-label="Remove {label} selection"><svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="m6 6 12 12M18 6 6 18"/></svg></button></div>
<div data-content-media-upload hidden><label class="content-media-dropzone" for="{key}-upload" data-content-media-dropzone><input class="sr-only" id="{key}-upload" type="file" accept="{accept}" data-content-media-file aria-describedby="{key}-upload-hint {key}-upload-status"><span class="content-media-drop-icon"><svg viewBox="0 0 24 24" width="24" height="24" aria-hidden="true"><path d="M12 16V3m-5 5 5-5 5 5M4 16v5h16v-5"/></svg></span><strong>Drag &amp; drop a file here</strong><span>or <u>browse files</u> from your device</span><small>Images, documents &amp; more &middot; Up to 10 MB</small></label>
<div class="content-media-source-divider"><span>or use an existing file</span></div><button class="secondary content-media-library-button" type="button" data-content-media-library aria-haspopup="dialog" aria-controls="content-media-picker"><svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><rect x="3" y="3" width="18" height="18" rx="3"/><circle cx="8" cy="8" r="1"/><path d="m21 16-6-6-7 8-3-3-2 2"/></svg>Choose from library</button>
<div class="content-media-retry-actions"><button class="secondary" type="button" data-content-media-submit hidden>Retry upload</button><button class="content-media-clear" type="button" data-content-media-clear hidden>Cancel file</button></div><p class="field-hint" id="{key}-upload-hint">Uploads are added to your library immediately. Save the form to keep your selection.</p><p class="content-media-upload-status" id="{key}-upload-status" data-content-media-status role="status" aria-live="polite"></p></div>
<noscript><p class="field-hint">Enable JavaScript to upload or choose media here.</p></noscript></div>"#,
                max_file = super::media::MAX_FILE,
                accept = super::media::ACCEPT,
                is_required = required_field,
            )
        }
        kind => {
            let (kind, extra) = match kind {
                "number" => ("number", " step=\"any\""),
                "date" => ("date", " min=\"0001-01-01\" max=\"9999-12-31\""),
                "url" => ("url", " maxlength=\"2048\""),
                _ => ("text", " maxlength=\"500\""),
            };
            format!(
                r#"<label for="{key}">{label} ({hint})</label><input id="{key}" type="{kind}" name="{key}" value="{input}"{extra}{required}>"#
            )
        }
    }
}

const RICH_TOOLBAR: &str = r#"<div class="content-rich-toolbar" role="toolbar" aria-label="Text formatting"><button type="button" data-rich-cmd="bold" title="Bold" aria-label="Bold"><b>B</b></button><button type="button" data-rich-cmd="italic" title="Italic" aria-label="Italic"><i>I</i></button><button type="button" data-rich-cmd="underline" title="Underline" aria-label="Underline"><u>U</u></button><button type="button" data-rich-cmd="strikeThrough" title="Strikethrough" aria-label="Strikethrough"><s>S</s></button><button type="button" data-rich-cmd="h1" title="Heading 1" aria-label="Heading 1">H1</button><button type="button" data-rich-cmd="h2" title="Heading 2" aria-label="Heading 2">H2</button><button type="button" data-rich-cmd="h3" title="Heading 3" aria-label="Heading 3">H3</button><button type="button" data-rich-cmd="h4" title="Heading 4" aria-label="Heading 4">H4</button><button type="button" data-rich-cmd="h5" title="Heading 5" aria-label="Heading 5">H5</button><button type="button" data-rich-cmd="insertUnorderedList" title="Bullet list" aria-label="Bullet list">&bull;&ndash;</button><button type="button" data-rich-cmd="insertOrderedList" title="Numbered list" aria-label="Numbered list">1&ndash;</button><button type="button" data-rich-cmd="createLink" title="Insert link" aria-label="Insert link"><svg viewBox="0 0 24 24" width="15" height="15" aria-hidden="true"><path d="M10 14a5 5 0 0 0 7.5.5l3-3a5 5 0 0 0-7-7l-1.5 1.5M14 10a5 5 0 0 0-7.5-.5l-3 3a5 5 0 0 0 7 7l1.5-1.5"/></svg></button><button type="button" data-rich-cmd="removeFormat" title="Clear formatting" aria-label="Clear formatting">Tx</button><button type="button" data-rich-expand title="Expand editor" aria-label="Expand editor" aria-pressed="false"><svg viewBox="0 0 24 24" width="15" height="15" aria-hidden="true"><path d="M8 3H3v5M16 3h5v5M21 16v5h-5M8 21H3v-5"/></svg></button><button class="content-rich-code-toggle" type="button" data-rich-code title="View HTML source" aria-label="View HTML source">&lt;/&gt;</button></div>"#;

fn rich_editor(hidden_input: &str, labelledby: &str) -> String {
    format!(
        "<div class=\"content-rich\" data-content-rich role=\"group\"{labelledby}>{hidden_input}{RICH_TOOLBAR}<div class=\"content-rich-editor\" data-content-rich-editor contenteditable=\"true\" role=\"textbox\" aria-multiline=\"true\"></div><textarea class=\"content-rich-source\" data-content-rich-source rows=\"10\" spellcheck=\"false\" aria-label=\"HTML source\" hidden></textarea></div>"
    )
}

/// `<template>` markup for each `blocks` field block type. Inner inputs never
/// carry a `name`, so only the serialized JSON hidden input reaches the server.
fn block_add_buttons(defs: &[BlockDef]) -> String {
    let mut html = String::from(
        r#"<button type="button" class="content-blocks-menu-item" role="menuitem" data-blocks-add="form" hidden>Form</button>"#,
    );
    if defs.is_empty() {
        for (slug, label) in [
            ("text", "Text"),
            ("heading", "Heading"),
            ("image", "Image"),
            ("quote", "Quote"),
            ("button", "Button"),
            ("divider", "Divider"),
        ] {
            html.push_str(&format!(
                r#"<button type="button" class="content-blocks-menu-item" role="menuitem" data-blocks-add="{slug}">{label}</button>"#
            ));
        }
    }
    for def in defs {
        html.push_str(&format!(
            r#"<button type="button" class="content-blocks-menu-item" role="menuitem" data-blocks-add="{}">{}</button>"#,
            web::escape(&def.slug),
            web::escape(&def.label)
        ));
    }
    html
}

/// Editor markup for one custom sub-field. `attr` is `data-block-field` for
/// direct block fields and `data-repeater-field` inside repeater items.
fn sub_field_markup(field: &SubFieldDef, attr: &str) -> String {
    let key = web::escape(&field.key);
    let label = web::escape(&field.label);
    let inner = match field.kind.as_str() {
        "text" => format!(
            r#"<label class="content-sub-label">{label}</label><input type="text" {attr}="{key}" maxlength="500">"#
        ),
        "long_text" => format!(
            r#"<label class="content-sub-label">{label}</label><textarea class="content-textarea" {attr}="{key}" rows="3" maxlength="10000"></textarea>"#
        ),
        "number" => format!(
            r#"<label class="content-sub-label">{label}</label><input type="number" step="any" {attr}="{key}">"#
        ),
        "url" => format!(
            r#"<label class="content-sub-label">{label}</label><input type="url" {attr}="{key}" maxlength="2048" placeholder="https://">"#
        ),
        "boolean" => format!(
            r#"<label class="content-checkbox"><input type="checkbox" {attr}="{key}" value="true"> {label}</label>"#
        ),
        "media" => format!(
            r#"<p class="content-sub-label">{label}</p><div class="content-sub-media"><input type="hidden" {attr}="{key}"><div class="content-media-selection" data-sub-image hidden><img class="content-media-preview" data-sub-thumb hidden alt=""><span class="content-media-file-icon" data-sub-icon><svg viewBox="0 0 24 24" width="24" height="24" aria-hidden="true"><path d="M14 3H5v18h14V8ZM14 3v6h5M8 14h8M8 17h5"/></svg></span><div><strong data-sub-name></strong><span>Selected media</span></div></div><div class="content-block-image-actions"><button type="button" class="secondary" data-sub-media>Choose from library</button><button type="button" class="secondary" data-sub-clear hidden>Remove</button></div></div>"#
        ),
        "link" => format!(
            r#"<p class="content-sub-label">{label}</p><div class="content-sub-link" data-sub-link="{key}"><input type="hidden" {attr}="{key}_label"><input type="hidden" {attr}="{key}_url"><input type="hidden" {attr}="{key}_target"><div class="content-media-selection" data-link-summary hidden><span class="content-media-file-icon"><svg viewBox="0 0 24 24" width="24" height="24" aria-hidden="true"><path d="M10 14a5 5 0 0 0 7.5.5l3-3a5 5 0 0 0-7-7l-1.5 1.5M14 10a5 5 0 0 0-7.5-.5l-3 3a5 5 0 0 0 7 7l1.5-1.5"/></svg></span><div><strong data-link-text></strong><span data-link-target-text></span></div></div><div class="content-block-image-actions"><button type="button" class="secondary" data-link-set>Set link</button><button type="button" class="secondary" data-link-clear hidden>Remove</button></div><dialog class="content-link-dialog"><p class="content-link-dialog-title">Set link</p><label class="content-link-dialog-field"><span>Link label</span><input type="text" data-link-label maxlength="200"></label><label class="content-link-dialog-field"><span>URL</span><input type="url" data-link-url maxlength="2048" placeholder="https://"></label><label class="content-link-dialog-field"><span>Target</span><select class="site-select" data-link-target><option value="_self">Same tab</option><option value="_blank">New tab</option></select></label><div class="content-link-dialog-actions"><button type="button" class="secondary" data-link-cancel>Cancel</button><button type="button" class="primary" data-link-apply>Apply link</button></div></dialog></div>"#
        ),
        "rich_text" => format!(
            r#"<p class="content-sub-label">{label}</p>{}"#,
            rich_editor(&format!(r#"<input type="hidden" {attr}="{key}">"#), "")
        ),
        "repeater" => {
            let mut item = String::new();
            for sub in &field.fields {
                item.push_str(&sub_field_markup(sub, "data-repeater-field"));
            }
            format!(
                r#"<div class="content-repeater" data-block-repeater="{key}"><p class="content-sub-label">{label}</p><div class="content-repeater-list" data-repeater-list></div><button type="button" class="secondary" data-repeater-add>Add item</button><template data-repeater-template><div class="content-repeater-item" data-repeater-item>{item}<button type="button" class="content-repeater-remove" data-repeater-remove>Remove item</button></div></template></div>"#
            )
        }
        _ => return String::new(),
    };
    format!(r#"<div class="content-sub-field">{inner}</div>"#)
}

fn block_templates(text_editor: &str, defs: &[BlockDef]) -> String {
    const CONTROLS: &str = r#"<span class="content-block-controls"><button type="button" data-block-move="-1" aria-label="Move block up"><svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true"><path d="M12 19V5m-5 5 5-5 5 5"/></svg></button><button type="button" data-block-move="1" aria-label="Move block down"><svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true"><path d="M12 5v14m-5-5 5 5 5-5"/></svg></button><button type="button" data-block-remove aria-label="Remove block"><svg viewBox="0 0 24 24" width="16" height="16" aria-hidden="true"><path d="m6 6 12 12M18 6 6 18"/></svg></button></span>"#;
    let block = |kind: &str, label: &str, body: &str| {
        format!(
            r#"<template data-block-template="{0}"><section class="content-block" data-content-block data-block-type="{0}"><header class="content-block-head"><strong>{1}</strong>{CONTROLS}</header>{body}</section></template>"#,
            web::escape(kind),
            web::escape(label),
        )
    };
    let mut html = String::new();
    html.push_str(&block("text", "Text", text_editor));
    html.push_str(&block(
        "heading",
        "Heading",
        r#"<input type="text" data-block-field="text" maxlength="500" placeholder="Heading text" aria-label="Heading text"><select class="site-select content-block-level" data-block-field="level" aria-label="Heading level"><option value="h2">Heading 2</option><option value="h3">Heading 3</option><option value="h4">Heading 4</option></select>"#,
    ));
    html.push_str(&block(
        "image",
        "Image",
        r#"<input type="hidden" data-block-field="url"><div class="content-block-image" data-block-image hidden><img alt=""></div><div class="content-block-image-actions"><button type="button" class="secondary" data-block-media>Choose from library</button><button type="button" class="secondary" data-block-image-clear hidden>Remove image</button></div><input type="text" data-block-field="alt" maxlength="500" placeholder="Alt text" aria-label="Alt text"><input type="text" data-block-field="caption" maxlength="500" placeholder="Caption (optional)" aria-label="Caption">"#,
    ));
    html.push_str(&block(
        "quote",
        "Quote",
        r#"<textarea class="content-textarea" data-block-field="text" rows="3" maxlength="2000" placeholder="Quote" aria-label="Quote"></textarea><input type="text" data-block-field="cite" maxlength="200" placeholder="Source (optional)" aria-label="Source">"#,
    ));
    html.push_str(&block(
        "button",
        "Button",
        r#"<input type="text" data-block-field="label" maxlength="200" placeholder="Button label" aria-label="Button label"><input type="url" data-block-field="url" maxlength="2048" placeholder="https://" aria-label="Button URL">"#,
    ));
    html.push_str(&block(
        "divider",
        "Divider",
        r#"<hr class="content-block-divider">"#,
    ));
    html.push_str(&block(
        "form",
        "Form",
        r#"<label class="content-sub-label">Choose a form<select class="site-select" data-block-field="form_id"><option value="">Choose a form</option></select></label><p class="field-hint">Only published forms appear on your website and accept submissions.</p>"#,
    ));
    for def in defs {
        let mut body = String::new();
        for field in &def.fields {
            body.push_str(&sub_field_markup(field, "data-block-field"));
        }
        html.push_str(&block(&def.slug, &def.label, &body));
    }
    html
}

const BUILTIN_BLOCKS: &[&str] = &[
    "text", "heading", "image", "quote", "button", "divider", "form",
];
const SUB_KINDS: &[&str] = &[
    "text",
    "long_text",
    "number",
    "url",
    "boolean",
    "media",
    "rich_text",
    "repeater",
    "link",
];

/// A custom block type declared in a `blocks` field's `config`.
#[derive(Clone, Debug)]
pub(super) struct BlockDef {
    pub(super) slug: String,
    pub(super) label: String,
    pub(super) fields: Vec<SubFieldDef>,
}

/// A field inside a custom block (or inside a `repeater` field's items).
#[derive(Clone, Debug)]
pub(super) struct SubFieldDef {
    pub(super) key: String,
    pub(super) label: String,
    pub(super) kind: String,
    pub(super) fields: Vec<SubFieldDef>,
}

fn valid_block_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && slug.as_bytes()[0].is_ascii_lowercase()
        && slug
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn parse_sub_fields(
    fields: Option<&serde_json::Value>,
    allow_repeater: bool,
) -> Result<Vec<SubFieldDef>, &'static str> {
    let Some(items) = fields.and_then(|fields| fields.as_array()) else {
        return Err("Each block's \"fields\" must be an array.");
    };
    if items.len() > 16 {
        return Err("Use at most 16 fields per block.");
    }
    let mut out = Vec::with_capacity(items.len());
    for field in items {
        let field = field.as_object().ok_or("Each field must be an object.")?;
        let key = field
            .get("key")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let label = field
            .get("label")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let kind = field
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if !valid_key(key, b'_')
            || !valid_label(label, 100)
            || !SUB_KINDS.contains(&kind)
            || (!allow_repeater && kind == "repeater")
            || out.iter().any(|f: &SubFieldDef| f.key == key)
        {
            return Err(
                "Give each field a unique key, a label, and a supported kind (text, long_text, number, url, boolean, media, rich_text, repeater, link).",
            );
        }
        let fields = if kind == "repeater" {
            parse_sub_fields(field.get("fields"), false)?
        } else {
            Vec::new()
        };
        out.push(SubFieldDef {
            key: key.to_owned(),
            label: label.to_owned(),
            kind: kind.to_owned(),
            fields,
        });
    }
    Ok(merge_link_pairs(out))
}

fn link_pair_label(label: &str) -> String {
    let label = label.trim_end();
    let merged = if label.to_ascii_lowercase().ends_with(" label") {
        label[..label.len() - 6].trim_end()
    } else {
        label
    };
    if merged.is_empty() {
        "Link".into()
    } else {
        merged.into()
    }
}

/// Existing block configs often model a link as separate `<key>_label` and
/// `<key>_url` fields. Present those pairs as one link popup while preserving
/// their established storage keys and template tokens.
fn merge_link_pairs(fields: Vec<SubFieldDef>) -> Vec<SubFieldDef> {
    let mut merged = HashMap::new();
    let mut skip = Vec::new();
    for (index, field) in fields.iter().enumerate() {
        let Some(base) = field.key.strip_suffix("_label") else {
            continue;
        };
        let url_key = format!("{base}_url");
        let Some(url_index) = fields.iter().position(|item| item.key == url_key) else {
            continue;
        };
        let target_key = format!("{base}_target");
        let target_index = fields.iter().position(|item| item.key == target_key);
        if field.kind != "text"
            || fields[url_index].kind != "url"
            || target_index
                .is_some_and(|item| !matches!(fields[item].kind.as_str(), "text" | "url"))
            || fields.iter().any(|item| item.key == base)
        {
            continue;
        }
        merged.insert(
            index,
            SubFieldDef {
                key: base.to_owned(),
                label: link_pair_label(&field.label),
                kind: "link".into(),
                fields: Vec::new(),
            },
        );
        skip.push(url_index);
        if let Some(index) = target_index {
            skip.push(index);
        }
    }
    fields
        .into_iter()
        .enumerate()
        .filter_map(|(index, field)| {
            if skip.contains(&index) {
                None
            } else {
                Some(merged.remove(&index).unwrap_or(field))
            }
        })
        .collect()
}

/// Parses and validates a `blocks` field's `config` JSON into block definitions.
/// Custom slugs may not shadow the built-in block types.
pub(super) fn parse_blocks_config(input: &str) -> Result<Vec<BlockDef>, &'static str> {
    if input.trim().is_empty() {
        return Ok(Vec::new());
    }
    if input.len() > 10_000 {
        return Err("The block configuration is too large (10 KB max).");
    }
    let value: serde_json::Value =
        serde_json::from_str(input).map_err(|_| "Block definitions must be valid JSON.")?;
    let blocks = value
        .get("blocks")
        .and_then(|blocks| blocks.as_array())
        .ok_or("The config must be a JSON object with a \"blocks\" array.")?;
    if blocks.len() > 16 {
        return Err("Define at most 16 custom blocks per field.");
    }
    let mut out = Vec::with_capacity(blocks.len());
    for block in blocks {
        let block = block.as_object().ok_or("Each block must be an object.")?;
        let slug = block
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let label = block
            .get("label")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if !valid_block_slug(slug)
            || BUILTIN_BLOCKS.contains(&slug)
            || !valid_label(label, 100)
            || out.iter().any(|b: &BlockDef| b.slug == slug)
        {
            return Err(
                "Give each block a unique slug (lowercase letters, numbers, hyphens) that is not a built-in block name, plus a label.",
            );
        }
        out.push(BlockDef {
            slug: slug.to_owned(),
            label: label.to_owned(),
            fields: parse_sub_fields(block.get("fields"), true)?,
        });
    }
    Ok(out)
}

fn block_str<'a>(
    block: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Option<&'a str> {
    block.get(key).and_then(|value| value.as_str())
}

fn valid_url(input: &str) -> bool {
    input.is_empty()
        || (input.len() <= 2048
            && input.parse::<axum::http::Uri>().is_ok_and(|uri| {
                matches!(uri.scheme_str(), Some("http" | "https"))
                    && uri
                        .authority()
                        .is_some_and(|authority| !authority.host().is_empty())
            }))
}

/// Validates one scalar sub-field value against its declared kind.
fn valid_sub_scalar(kind: &str, input: &str) -> bool {
    match kind {
        "text" => input.chars().count() <= 500 && !input.chars().any(char::is_control),
        "long_text" | "rich_text" => {
            input.len() <= if kind == "long_text" { 10000 } else { 20000 }
                && !input
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        }
        "number" => input.is_empty() || input.parse::<f64>().is_ok_and(f64::is_finite),
        "url" => valid_url(input),
        "boolean" => matches!(input, "" | "true"),
        "media" => input.is_empty() || (input.len() <= 2048 && input.starts_with("/uploads/")),
        "link_target" => matches!(input, "" | "_self" | "_blank"),
        _ => false,
    }
}

/// A `link` sub-field stores three scalar keys derived from its key so the
/// theme can use `{{key_label}}`, `{{key_url}}` and `{{key_target}}`.
fn link_parts(key: &str) -> [(String, &'static str); 3] {
    [
        (format!("{key}_label"), "text"),
        (format!("{key}_url"), "url"),
        (format!("{key}_target"), "link_target"),
    ]
}

/// Whether `key`/`value` is a valid stored pair for this sub-field.
fn sub_field_matches(field: &SubFieldDef, key: &str, value: &serde_json::Value) -> bool {
    if field.kind == "link" {
        return link_parts(&field.key).iter().any(|(part, kind)| {
            *part == key
                && value
                    .as_str()
                    .is_some_and(|input| valid_sub_scalar(kind, input))
        });
    }
    field.key == key && valid_sub_value(field, value)
}

/// Validates one sub-field value; repeaters hold an array of objects.
fn valid_sub_value(def: &SubFieldDef, value: &serde_json::Value) -> bool {
    if def.kind == "repeater" {
        let Some(items) = value.as_array() else {
            return false;
        };
        return items.len() <= 64
            && items.iter().all(|item| {
                let Some(object) = item.as_object() else {
                    return false;
                };
                object
                    .iter()
                    .all(|(key, value)| def.fields.iter().any(|f| sub_field_matches(f, key, value)))
            });
    }
    value
        .as_str()
        .is_some_and(|input| valid_sub_scalar(&def.kind, input))
}

fn valid_custom_block(block: &serde_json::Map<String, serde_json::Value>, def: &BlockDef) -> bool {
    block.iter().all(|(key, value)| {
        key == "type"
            || def
                .fields
                .iter()
                .any(|field| sub_field_matches(field, key, value))
    })
}

fn valid_block(block: &serde_json::Map<String, serde_json::Value>, defs: &[BlockDef]) -> bool {
    if !block
        .values()
        .all(|value| value.is_string() || value.is_array())
    {
        return false;
    }
    let Some(kind) = block_str(block, "type") else {
        return false;
    };
    let keys_ok = |allowed: &[&str]| block.keys().all(|key| allowed.contains(&key.as_str()));
    let text_ok = |key: &str, max: usize| {
        block_str(block, key)
            .is_none_or(|text| text.chars().count() <= max && !text.chars().any(char::is_control))
    };
    match kind {
        "heading" => {
            keys_ok(&["type", "level", "text"])
                && text_ok("text", 500)
                && matches!(
                    block_str(block, "level"),
                    None | Some("h2") | Some("h3") | Some("h4")
                )
        }
        "text" => {
            keys_ok(&["type", "html"])
                && block_str(block, "html").is_none_or(|html| {
                    html.len() <= 20000
                        && !html
                            .chars()
                            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
                })
        }
        "image" => {
            keys_ok(&["type", "url", "alt", "caption"])
                && block_str(block, "url").is_none_or(|url| {
                    url.is_empty() || (url.len() <= 2048 && url.starts_with("/uploads/"))
                })
                && text_ok("alt", 500)
                && text_ok("caption", 500)
        }
        "quote" => {
            keys_ok(&["type", "text", "cite"]) && text_ok("text", 2000) && text_ok("cite", 200)
        }
        "button" => {
            keys_ok(&["type", "label", "url"])
                && text_ok("label", 200)
                && block_str(block, "url").is_none_or(valid_url)
        }
        "divider" => keys_ok(&["type"]),
        "form" => {
            keys_ok(&["type", "form_id"])
                && block_str(block, "form_id")
                    .is_some_and(|id| id.parse::<u64>().is_ok_and(|id| id > 0))
        }
        custom => defs
            .iter()
            .find(|def| def.slug == custom)
            .is_some_and(|def| valid_custom_block(block, def)),
    }
}

pub(super) fn valid_blocks(input: &str, defs: &[BlockDef]) -> bool {
    if input.len() > 50_000 {
        return false;
    }
    let input = input.trim();
    let input = if input.is_empty() { "[]" } else { input };
    let Ok(blocks) = serde_json::from_str::<Vec<serde_json::Map<String, serde_json::Value>>>(input)
    else {
        return false;
    };
    blocks.len() <= 64 && blocks.iter().all(|block| valid_block(block, defs))
}

fn clean_rich_text(input: &str) -> String {
    static CLEANER: LazyLock<ammonia::Builder<'static>> = LazyLock::new(|| {
        let mut builder = ammonia::Builder::default();
        builder.add_tag_attribute_values("a", "target", ["_blank"]);
        builder
    });
    CLEANER.clean(input).to_string()
}

fn stored_sub_scalar(kind: &str, value: &serde_json::Value) -> serde_json::Value {
    let input = value.as_str().unwrap_or_default();
    if kind == "rich_text" {
        clean_rich_text(input).into()
    } else {
        input.into()
    }
}

fn stored_sub_value(def: &SubFieldDef, value: &serde_json::Value) -> serde_json::Value {
    if def.kind == "repeater" {
        let items = value.as_array().map(Vec::as_slice).unwrap_or_default();
        return serde_json::Value::Array(
            items
                .iter()
                .filter_map(|item| {
                    let object = item.as_object()?;
                    let mut out = serde_json::Map::new();
                    for field in &def.fields {
                        store_sub_field(object, field, &mut out);
                    }
                    Some(serde_json::Value::Object(out))
                })
                .collect(),
        );
    }
    stored_sub_scalar(&def.kind, value)
}

/// Copies one declared sub-field from a block (or repeater item) into `out`,
/// expanding `link` fields into their `_label`/`_url`/`_target` parts.
fn store_sub_field(
    object: &serde_json::Map<String, serde_json::Value>,
    field: &SubFieldDef,
    out: &mut serde_json::Map<String, serde_json::Value>,
) {
    if field.kind == "link" {
        for (part, kind) in link_parts(&field.key) {
            if let Some(value) = object.get(&part) {
                out.insert(part, stored_sub_scalar(kind, value));
            }
        }
    } else if let Some(value) = object.get(&field.key) {
        out.insert(field.key.clone(), stored_sub_value(field, value));
    }
}

fn stored_blocks(input: &str, defs: &[BlockDef]) -> String {
    let Ok(blocks) = serde_json::from_str::<Vec<serde_json::Map<String, serde_json::Value>>>(input)
    else {
        return "[]".into();
    };
    let cleaned: Vec<serde_json::Value> = blocks
        .iter()
        .filter_map(|block| {
            let kind = block_str(block, "type")?;
            let text = |key: &str| block_str(block, key).unwrap_or_default().to_owned();
            let mut out = serde_json::Map::new();
            out.insert("type".into(), kind.into());
            match kind {
                "heading" => {
                    let level = block_str(block, "level")
                        .filter(|level| matches!(*level, "h2" | "h3" | "h4"))
                        .unwrap_or("h2");
                    out.insert("level".into(), level.into());
                    out.insert("text".into(), text("text").into());
                }
                "text" => {
                    out.insert("html".into(), clean_rich_text(&text("html")).into());
                }
                "image" => {
                    for key in ["url", "alt", "caption"] {
                        out.insert(key.into(), text(key).into());
                    }
                }
                "quote" => {
                    out.insert("text".into(), text("text").into());
                    out.insert("cite".into(), text("cite").into());
                }
                "button" => {
                    out.insert("label".into(), text("label").into());
                    out.insert("url".into(), text("url").into());
                }
                "divider" => {}
                "form" => {
                    out.insert("form_id".into(), text("form_id").into());
                }
                custom => {
                    let def = defs.iter().find(|def| def.slug == custom)?;
                    for field in &def.fields {
                        store_sub_field(block, field, &mut out);
                    }
                }
            }
            Some(serde_json::Value::Object(out))
        })
        .collect();
    serde_json::to_string(&cleaned).unwrap_or_else(|_| "[]".into())
}

pub(super) fn valid_field_value(kind: &str, input: &str, defs: &[BlockDef]) -> bool {
    match kind {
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
        "url" => valid_url(input),
        "media" => input.is_empty() || (input.len() <= 2048 && input.starts_with("/uploads/")),
        "rich_text" => {
            input.len() <= 20000
                && !input
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        }
        "blocks" => valid_blocks(input, defs),
        _ => false,
    }
}

pub(super) fn field_stored_value(kind: &str, input: &str, defs: &[BlockDef]) -> String {
    if kind == "boolean" {
        (input == "true").to_string()
    } else if kind == "rich_text" {
        clean_rich_text(input)
    } else if kind == "blocks" {
        stored_blocks(input, defs)
    } else {
        input.to_owned()
    }
}

pub(super) fn media_picker_dialog() -> &'static str {
    r#"<dialog id="content-media-picker" class="content-media-picker" aria-labelledby="content-picker-heading">
<header class="content-picker-heading"><div><p class="eyebrow">WORKSPACE MEDIA</p><h2 id="content-picker-heading">Choose from library</h2><p>Select a file to use in this field.</p></div><button type="button" data-content-picker-close aria-label="Close media library"><svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path d="m6 6 12 12M18 6 6 18"/></svg></button></header>
<div class="content-picker-search"><label class="sr-only" for="content-picker-search">Search media by file name</label><input id="content-picker-search" type="search" placeholder="Search by file name..." maxlength="100" data-content-picker-search></div>
<p class="content-picker-status" data-content-picker-status role="status" aria-live="polite"></p><div class="content-picker-grid" data-content-picker-grid></div>
<input type="file" data-content-picker-file hidden>
<div class="content-picker-footer"><div><a href="/ord-manage/media" target="_blank" rel="noopener noreferrer">Manage media library</a><button class="secondary" type="button" data-content-picker-upload>Upload new</button></div><div><button class="secondary" type="button" data-content-picker-previous>Previous</button><span data-content-picker-page>Page 1</span><button class="secondary" type="button" data-content-picker-next>Next</button></div></div></dialog>"#
}

fn permalink_links(item: &Collection, values: &Values, saved: bool) -> String {
    let Some(pattern) = item.permalink_pattern.as_deref() else {
        return format!(
            r#"<p class="field-hint w-full mt-4">Public pages are disabled. <a href="/ord-manage/content-types/{}">Set a collection permalink pattern</a> to enable them.</p>"#,
            item.id
        );
    };
    let links = if saved && value(values, "status") == "published" {
        permalinks::preview_path(item.workspace_id, pattern, value(values, "slug").trim(), item.permalink_slash)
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

pub(super) async fn media_options(pool: &MySqlPool, workspace_id: u64) -> Vec<(String, String)> {
    sqlx::query(&crate::db::sql("SELECT CAST(public_key AS CHAR CHARACTER SET utf8mb4) AS public_key, filename, original_name FROM media_assets WHERE workspace_id = ? ORDER BY created_at DESC, id DESC LIMIT 200"))
        .bind(workspace_id)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|row| {
            let key: String = row.get("public_key");
            let filename: String = row.get("filename");
            (format!("/uploads/{key}/{filename}"), row.get("original_name"))
        })
        .collect()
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
    let definitions = match fields_with_plugins(&state.pool, ctx.workspace_id, item.id).await {
        Ok(fields) => fields,
        Err(response) => return response,
    };
    let metadata = if let Some(entry_id) = entry_id {
        match sqlx::query(&crate::db::sql("SELECT DATE_FORMAT(e.created_at, '%Y-%m-%d %H:%i:%s') AS created, DATE_FORMAT(e.updated_at, '%Y-%m-%d %H:%i:%s') AS updated, w.timezone, w.date_format, w.time_format FROM content_entries e JOIN content_types t ON t.id = e.content_type_id JOIN workspaces w ON w.id = t.workspace_id WHERE e.id = ? AND t.id = ? AND w.id = ? AND w.owner_id = ?"))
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
    let relation = if item.slug == "companies" || values.contains_key("relation_id") {
        let selected = match relation_ids(values) {
            Ok(ids) => ids,
            Err(response) => return response,
        };
        let options = match relation_options(&state.pool, ctx.workspace_id, item.id, selected).await
        {
            Ok(options) => options,
            Err(response) => return response,
        };
        format!(
            r#"<fieldset class="relation-picker"><legend>Linked entries</legend><input type="hidden" name="relation_id" value=""><div class="relation-groups">{options}</div></fieldset>"#
        )
    } else {
        String::new()
    };
    let links = format!(
        "{metadata}{}",
        permalink_links(item, values, entry_id.is_some() && error.is_none())
    );
    let media = if definitions.iter().any(|field| field.kind == "media") {
        media_options(&state.pool, ctx.workspace_id).await
    } else {
        Vec::new()
    };
    // `post-{collection}-*.html` files in the active theme are selectable as
    // this entry's page template.
    let templates =
        super::themes::resolved_theme(&state.pool, ctx.workspace_id, item.theme.clone())
            .await
            .map(|theme| {
                let prefix = format!("{}-", item.slug);
                let mut keys: Vec<String> = theme
                    .posts
                    .keys()
                    .filter(|key| key.starts_with(&prefix))
                    .cloned()
                    .collect();
                keys.sort();
                keys
            })
            .unwrap_or_default();
    let mut body = entry_form(
        item,
        &definitions,
        values,
        &hidden(state, headers, ctx),
        entry_id,
        feedback,
        (&relation, &links),
        &media,
        (&ctx.site_title, &ctx.domain, &favicon_url(&ctx)),
        &templates,
    );
    if definitions.iter().any(|field| field.kind == "blocks") {
        body.push_str(&super::plugins::forms::selector(&state.pool, ctx.workspace_id).await);
    }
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
    let values = Values::from([("status".into(), "published".into())]);
    Ok(entry_page(&state, &headers, &ctx, &item, None, &values, None).await)
}

async fn edit_entry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, entry_id)): Path<(u64, u64)>,
    Query(flags): Query<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let row = database(
        sqlx::query(&crate::db::sql(
            "SELECT title, status, slug, hidden, template, CAST(data AS CHAR) AS data,
        EXISTS(SELECT 1 FROM business_import_sources WHERE entry_id = e.id) AS imported
        FROM content_entries e WHERE id = ? AND content_type_id = ? AND status <> 'trash'",
        ))
        .bind(entry_id)
        .bind(id)
        .fetch_optional(&state.pool)
        .await,
    )?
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
    let targets = linked_targets(&state.pool, entry_id).await?;
    if !targets.is_empty() || row.get::<i32, _>("imported") != 0 {
        values.insert("relation_id".into(), String::new());
        for target in targets {
            values.insert(format!("link_target_{target}"), "1".into());
        }
    }
    values.insert("title".into(), row.get("title"));
    values.insert("status".into(), row.get("status"));
    values.insert(
        "slug".into(),
        row.get::<Option<String>, _>("slug").unwrap_or_default(),
    );
    values.insert(
        "hidden".into(),
        if row.get::<i32, _>("hidden") != 0 {
            "1".into()
        } else {
            String::new()
        },
    );
    values.insert("template".into(), row.get::<String, _>("template"));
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
        r#"<section class="w-full"><nav class="entry-breadcrumbs" aria-label="Breadcrumb"><ol><li><a href="/ord-manage/">Dashboard</a></li><li><a href="/ord-manage/content-types/{id}/entries">{name}</a></li><li aria-current="page">Move to Trash</li></ol></nav><section class="card"><h1>Move entry to Trash?</h1><p class="intro">Move <strong>{title}</strong> to Trash? Its public page will be removed. You can restore this entry as a draft from Trash at any time.</p><form method="post" action="/ord-manage/content-types/{id}/entries/{entry_id}/delete">{hidden}<input type="hidden" name="confirm" value="delete"><div class="content-actions"><button class="entry-delete-confirm" type="submit">Move to Trash</button><a href="/ord-manage/content-types/{id}/entries/{entry_id}/edit">Cancel</a></div></form></section></section>"#
    )
}

fn purge_entry_confirmation(item: &Collection, entry_id: u64, title: &str, hidden: &str) -> String {
    let id = item.id;
    let name = web::escape(&item.name);
    let title = web::escape(title);
    format!(
        r#"<section class="w-full"><nav class="entry-breadcrumbs" aria-label="Breadcrumb"><ol><li><a href="/ord-manage/">Dashboard</a></li><li><a href="/ord-manage/content-types/{id}/entries?view=trash">{name}</a></li><li aria-current="page">Delete permanently</li></ol></nav><section class="card"><h1>Delete entry permanently?</h1><p class="intro">Permanently delete <strong>{title}</strong>? Its content and URL are removed for good. This cannot be undone.</p><form method="post" action="/ord-manage/content-types/{id}/entries/{entry_id}/delete">{hidden}<input type="hidden" name="confirm" value="delete"><div class="content-actions"><button class="entry-delete-confirm" type="submit">Delete permanently</button><a href="/ord-manage/content-types/{id}/entries?view=trash">Cancel</a></div></form></section></section>"#
    )
}

async fn confirm_delete_collection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let count: i64 = database(
        sqlx::query_scalar(&crate::db::sql(
            "SELECT COUNT(*) FROM content_entries WHERE content_type_id = ?",
        ))
        .bind(id)
        .fetch_one(&state.pool)
        .await,
    )?;
    let name = web::escape(&item.name);
    let entries = if count == 0 {
        "This collection has no entries.".to_owned()
    } else if count == 1 {
        "Its 1 entry will also be permanently deleted.".to_owned()
    } else {
        format!("All {count} entries will also be permanently deleted.")
    };
    let body = format!(
        r#"<section class="w-full"><nav class="entry-breadcrumbs" aria-label="Breadcrumb"><ol><li><a href="/ord-manage/">Dashboard</a></li><li><a href="/ord-manage/content-types">Content types</a></li><li aria-current="page">Delete collection</li></ol></nav><section class="card"><h1>Delete collection?</h1><p class="intro">Permanently delete <strong>{name}</strong>, its fields, and its permalink settings? {entries} This cannot be undone.</p><form method="post" action="/ord-manage/content-types/{id}/delete">{hidden}<input type="hidden" name="confirm" value="delete"><div class="content-actions"><button class="entry-delete-confirm" type="submit">Delete permanently</button><a href="/ord-manage/content-types/{id}">Cancel</a></div></form></section></section>"#,
        id = item.id,
        hidden = hidden(&state, &headers, &ctx),
    );
    Ok(page(
        &state,
        &headers,
        &ctx,
        "Delete collection",
        &body,
        Some(id),
        StatusCode::OK,
    )
    .await)
}

async fn delete_collection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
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
            "Confirm deletion before deleting this collection.",
        ));
    }
    let result = database(
        sqlx::query(&crate::db::sql(
            "DELETE FROM content_types WHERE id = ? AND workspace_id = ?",
        ))
        .bind(id)
        .bind(ctx.workspace_id)
        .execute(&state.pool)
        .await,
    )?;
    if result.rows_affected() == 0 {
        return Err(failure(StatusCode::NOT_FOUND, "Collection not found."));
    }
    Ok(web::redirect(
        &headers,
        "/ord-manage/content-types?deleted=1",
    ))
}

async fn confirm_delete_entry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, entry_id)): Path<(u64, u64)>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let row = database(
        sqlx::query(&crate::db::sql(
            "SELECT title, status FROM content_entries WHERE id = ? AND content_type_id = ?",
        ))
        .bind(entry_id)
        .bind(id)
        .fetch_optional(&state.pool)
        .await,
    )?
    .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Entry not found."))?;
    let title: String = row.get("title");
    let (body, heading) = if row.get::<String, _>("status") == "trash" {
        (
            purge_entry_confirmation(&item, entry_id, &title, &hidden(&state, &headers, &ctx)),
            "Delete permanently",
        )
    } else {
        (
            delete_confirmation(&item, entry_id, &title, &hidden(&state, &headers, &ctx)),
            "Move to Trash",
        )
    };
    Ok(page(
        &state,
        &headers,
        &ctx,
        heading,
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
    let trashed: Option<String> = database(
        sqlx::query_scalar(&crate::db::sql(
            "SELECT status FROM content_entries WHERE id = ? AND content_type_id = ?",
        ))
        .bind(entry_id)
        .bind(id)
        .fetch_optional(&state.pool)
        .await,
    )?;
    if trashed.as_deref() == Some("trash") {
        delete_trash_entries(&state.pool, ctx.workspace_id, id, &[entry_id]).await?;
        return Ok(web::redirect(
            &headers,
            &format!("/ord-manage/content-types/{id}/entries?view=trash&purged=1"),
        ));
    }
    change_entry_status(
        &state.pool,
        ctx.workspace_id,
        id,
        &[entry_id],
        "trash",
        false,
    )
    .await?;
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/content-types/{id}/entries?trashed=1"),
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
        sqlx::query(&crate::db::sql(
            "SELECT id FROM content_types WHERE id = ? AND workspace_id = ? FOR UPDATE",
        ))
        .bind(id)
        .bind(ctx.workspace_id)
        .fetch_one(&mut *tx)
        .await,
    )?;
    let existing_slug = if let Some(entry_id) = entry_id {
        let row = database(
            sqlx::query(&crate::db::sql(
                "SELECT id, slug FROM content_entries WHERE id = ? AND content_type_id = ? AND status <> 'trash'",
            ))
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
    let definitions = fields_with_plugins(&state.pool, ctx.workspace_id, id).await?;
    let data = match validate_entry(&definitions, &values, item.permalink_pattern.as_deref()) {
        Ok(data) => {
            let payload = serde_json::Value::Object(
                data.into_iter()
                    .map(|(key, value)| (key, serde_json::Value::String(value)))
                    .collect(),
            );
            let payload = super::plugins::transform(
                &state.pool,
                ctx.workspace_id,
                "content.before_save",
                payload,
            )
            .await;
            let data: Values = payload
                .as_object()
                .map(|object| {
                    object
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
                        .collect()
                })
                .unwrap_or_default();
            serde_json::to_string(&data).map_err(|_| {
                failure(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Could not save this entry.",
                )
            })?
        }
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
    let duplicate = database(sqlx::query_scalar::<_, u64>(&crate::db::sql("SELECT id FROM content_entries WHERE content_type_id = ? AND slug = ? AND id <> ? LIMIT 1"))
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
    let hidden = i32::from(value(&values, "hidden") == "1");
    // Only theme-provided `post-{collection}-*.html` templates are storable;
    // anything else falls back to the collection default.
    let template = {
        let requested = value(&values, "template");
        if requested.starts_with(&format!("{}-", item.slug))
            && super::themes::resolved_theme(&state.pool, ctx.workspace_id, item.theme.clone())
                .await
                .is_some_and(|theme| theme.posts.contains_key(requested))
        {
            requested.to_owned()
        } else {
            String::new()
        }
    };
    let saved_id = if let Some(entry_id) = entry_id {
        database(sqlx::query(&crate::db::sql("UPDATE content_entries SET title = ?, status = ?, data = ?, slug = ?, hidden = ?, template = ?, updated_at = UTC_TIMESTAMP() WHERE id = ? AND content_type_id = ?"))
            .bind(value(&values, "title").trim()).bind(value(&values, "status")).bind(data).bind(&slug).bind(hidden).bind(&template).bind(entry_id).bind(id).execute(&mut *tx).await)?;
        entry_id
    } else {
        database(sqlx::query(&crate::db::sql("INSERT INTO content_entries (content_type_id, title, status, data, slug, hidden, template, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, UTC_TIMESTAMP(), UTC_TIMESTAMP())"))
            .bind(id).bind(value(&values, "title").trim()).bind(value(&values, "status")).bind(data).bind(&slug).bind(hidden).bind(&template).execute(&mut *tx).await)?.last_insert_id()
    };
    // A missing picker means leave links untouched. An empty picker clears them.
    if value(&values, "relation_id") != "keep"
        && (values.contains_key("relation_id")
            || values.keys().any(|k| k.starts_with("link_target_")))
    {
        let selected = relation_ids(&values)?;
        let previous = linked_targets(&mut *tx, saved_id).await?;
        if selected != previous {
            let added = selected.difference(&previous).copied().collect();
            check_relations(&mut tx, ctx.workspace_id, id, &added).await?;
            database(
                sqlx::query(&crate::db::sql(
                    "DELETE FROM content_entry_relations WHERE entry_id = ?",
                ))
                .bind(saved_id)
                .execute(&mut *tx)
                .await,
            )?;
            link_entry(&mut tx, saved_id, &selected).await?;
        }
    }
    database(tx.commit().await)?;
    let _ = super::plugins::transform(
        &state.pool,
        ctx.workspace_id,
        "content.after_save",
        serde_json::json!({
            "id": saved_id,
            "title": value(&values, "title").trim(),
            "status": value(&values, "status"),
            "slug": slug,
        }),
    )
    .await;
    Ok(web::redirect(
        headers,
        &format!("/ord-manage/content-types/{id}/entries/{saved_id}/edit?saved=1"),
    ))
}

const CSV_MAX_ROWS: usize = 1000;
const CSV_MAX_COLUMNS: usize = 64;
const CSV_MAX_INPUT: usize = 900_000;

/// Parses CSV text with a `,`, `;` or tab delimiter (auto-detected on the first
/// line), RFC-4180 quoting, `""` escapes and newlines inside quoted cells.
fn parse_csv(input: &str) -> Result<Vec<Vec<String>>, &'static str> {
    let input = input.trim_start_matches('\u{feff}');
    if input.is_empty() {
        return Err("The CSV file is empty.");
    }
    let first = input.lines().next().unwrap_or_default();
    let delimiter = [',', ';', '\t']
        .into_iter()
        .max_by_key(|delimiter| {
            let mut inside = false;
            first
                .chars()
                .filter(|c| {
                    if *c == '"' {
                        inside = !inside;
                    }
                    *c == *delimiter && !inside
                })
                .count()
        })
        .unwrap_or(',');
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    cell.push('"');
                }
                '"' => quoted = false,
                _ => cell.push(c),
            }
        } else if c == '"' && cell.is_empty() {
            quoted = true;
        } else if c == delimiter {
            row.push(std::mem::take(&mut cell));
        } else if c == '\n' {
            row.push(std::mem::take(&mut cell));
            rows.push(std::mem::take(&mut row));
            if rows.len() > CSV_MAX_ROWS {
                return Err("The CSV contains more than 1,000 rows.");
            }
        } else if c != '\r' {
            cell.push(c);
        }
        if cell.len() > 10_000 {
            return Err("A CSV cell exceeds 10,000 characters.");
        }
        if row.len() > CSV_MAX_COLUMNS {
            return Err("The CSV contains more than 64 columns.");
        }
    }
    if quoted {
        return Err("The CSV contains an unterminated quoted value.");
    }
    row.push(cell);
    if row.iter().any(|c| !c.trim().is_empty()) || rows.is_empty() {
        rows.push(row);
    }
    Ok(rows)
}

fn csv_cell(row: &[String], column: usize) -> &str {
    row.get(column)
        .map(String::as_str)
        .unwrap_or_default()
        .trim()
}

/// Alphanumeric-only lowercase key so `Company Name`, `company-name` and
/// `company_name` all match the `company_name` field.
fn column_key(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn match_column(headers: &[String], candidates: &[&str]) -> Option<usize> {
    headers.iter().position(|header| {
        let key = column_key(header);
        !key.is_empty() && candidates.iter().any(|c| key == column_key(c))
    })
}

fn column_select(name: &str, headers: &[String], selected: Option<usize>) -> String {
    let mut options = String::from(r#"<option value="">— Don't import —</option>"#);
    for (index, header) in headers.iter().enumerate() {
        let label = if header.trim().is_empty() {
            format!("Column {}", index + 1)
        } else {
            header.trim().to_owned()
        };
        let chosen = if selected == Some(index) {
            " selected"
        } else {
            ""
        };
        options.push_str(&format!(
            r#"<option value="{index}"{chosen}>{}</option>"#,
            web::escape(&label)
        ));
    }
    format!(r#"<select class="site-select" name="{name}">{options}</select>"#)
}

async fn import_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let definitions = fields_with_plugins(&state.pool, ctx.workspace_id, id).await?;
    let name = web::escape(&item.name);
    let keys = definitions
        .iter()
        .map(|field| format!("<code>{}</code>", web::escape(&field.key)))
        .collect::<Vec<_>>()
        .join(", ");
    let keys = if keys.is_empty() {
        String::from("no custom fields yet")
    } else {
        format!("field keys {keys}")
    };
    let body = format!(
        r#"<section class="w-full"><div class="mb-6"><p class="mb-2 text-xs font-bold tracking-[.12em] text-slate-500">COLLECTION ENTRIES</p><h1>Import into {name}</h1><a class="text-sm font-semibold text-brand underline-offset-4 hover:underline" href="/ord-manage/content-types/{id}/entries">Back to entries</a></div>
<section class="card"><h2>Import entries from CSV</h2><p class="field-hint">Upload a <code>.csv</code> file or paste CSV content below. The first row is used as column headers — on the next step you match each column to a field. Comma, semicolon and tab-delimited files are supported (up to 1,000 rows).</p>
<form method="post" action="/ord-manage/content-types/{id}/import" enctype="multipart/form-data">{hidden}
<label for="import-file">CSV file</label><input class="site-file" id="import-file" type="file" name="file" accept=".csv,text/csv">
<div class="content-media-source-divider"><span>or paste CSV content</span></div>
<textarea class="content-textarea collection-code-input" id="import-csv" name="csv" rows="8" spellcheck="false" placeholder="title,adres,telefoon&#10;Lady Cakery,Baker Street 1,0612345678" aria-label="Paste CSV content"></textarea>
<p class="field-hint">This collection has {keys}. Columns that match a key are preselected on the next step.</p>
<button class="site-action" type="submit">Continue</button></form></section></section>"#,
        hidden = hidden(&state, &headers, &ctx)
    );
    Ok(page(
        &state,
        &headers,
        &ctx,
        "Import entries",
        &body,
        Some(id),
        StatusCode::OK,
    )
    .await)
}

async fn import_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    mut multipart: Multipart,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let mut values = Values::new();
    let mut csv = String::new();
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| failure(StatusCode::BAD_REQUEST, "The upload could not be read."))?
    {
        let name = field.name().unwrap_or_default().to_owned();
        if name == "file" {
            let bytes = field
                .bytes()
                .await
                .map_err(|_| failure(StatusCode::BAD_REQUEST, "The CSV file could not be read."))?;
            if bytes.len() > CSV_MAX_INPUT {
                return Err(failure(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "The CSV file is larger than 900 KB.",
                ));
            }
            if !bytes.is_empty() {
                csv = String::from_utf8_lossy(&bytes).into_owned();
            }
        } else if !name.is_empty() {
            let text = field
                .text()
                .await
                .map_err(|_| failure(StatusCode::BAD_REQUEST, "The form could not be read."))?;
            values.insert(name, text);
        }
    }
    verify(&state, &headers, &ctx, &values)?;
    if csv.trim().is_empty() {
        csv = values.remove("csv").unwrap_or_default();
    }
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let definitions = fields_with_plugins(&state.pool, ctx.workspace_id, id).await?;
    if csv.trim().is_empty() {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Choose a CSV file or paste CSV content first.",
        ));
    }
    let rows = parse_csv(&csv).map_err(|message| failure(StatusCode::BAD_REQUEST, message))?;
    if rows.len() < 2 {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "The CSV needs a header row plus at least one data row.",
        ));
    }
    let csv_headers = &rows[0];
    let preview_rows = rows
        .iter()
        .skip(1)
        .filter(|row| row.iter().any(|c| !c.trim().is_empty()))
        .take(3)
        .map(|row| {
            let cells = csv_headers
                .iter()
                .enumerate()
                .map(|(index, _)| {
                    let cell = csv_cell(row, index);
                    let cell = cell.chars().take(80).collect::<String>();
                    format!("<td>{}</td>", web::escape(&cell))
                })
                .collect::<String>();
            format!("<tr>{cells}</tr>")
        })
        .collect::<String>();
    let head_cells = csv_headers
        .iter()
        .enumerate()
        .map(|(index, header)| {
            let label = if header.trim().is_empty() {
                format!("Column {}", index + 1)
            } else {
                header.trim().to_owned()
            };
            format!("<th>{}</th>", web::escape(&label))
        })
        .collect::<String>();
    let mut map_rows = format!(
        r#"<div class="import-map-row"><div><span class="import-map-label">Title</span><span class="import-map-meta">required</span></div>{}</div>
<div class="import-map-row"><div><span class="import-map-label">Slug</span><span class="import-map-meta">optional, generated from the title</span></div>{}</div>"#,
        column_select(
            "map_title",
            csv_headers,
            match_column(csv_headers, &["title", "name", "titel", "naam", "heading"])
        ),
        column_select(
            "map_slug",
            csv_headers,
            match_column(csv_headers, &["slug", "permalink"])
        )
    );
    for field in &definitions {
        let label = web::escape(&field.label);
        let key = web::escape(&field.key);
        map_rows.push_str(&format!(
            r#"<div class="import-map-row"><div><span class="import-map-label">{label}</span><span class="import-map-meta"><code>{key}</code> · {}</span></div>{}</div>"#,
            web::escape(&field.kind),
            column_select(
                &format!("map_{}", field.key),
                csv_headers,
                match_column(csv_headers, &[&field.key, &field.label])
            )
        ));
    }
    let data_rows = rows
        .iter()
        .skip(1)
        .filter(|row| row.iter().any(|c| !c.trim().is_empty()))
        .count();
    let name = web::escape(&item.name);
    let body = format!(
        r#"<section class="w-full"><div class="mb-6"><p class="mb-2 text-xs font-bold tracking-[.12em] text-slate-500">COLLECTION ENTRIES</p><h1>Import into {name}</h1><a class="text-sm font-semibold text-brand underline-offset-4 hover:underline" href="/ord-manage/content-types/{id}/import">Start over</a></div>
<section class="card mb-6"><h2>Preview — {data_rows} rows</h2><div class="collection-table-scroll"><table class="site-table"><thead><tr>{head_cells}</tr></thead><tbody>{preview_rows}</tbody></table></div></section>
<section class="card"><h2>Match columns to fields</h2><p class="field-hint">Choose which CSV column fills each field. Rows that fail field validation are skipped and reported.</p>
<form method="post" action="/ord-manage/content-types/{id}/import/run">{hidden}<textarea name="csv" hidden>{csv}</textarea>
{map_rows}
<div class="import-map-row"><div><span class="import-map-label">Import as</span><span class="import-map-meta">status for every row</span></div><select class="site-select" name="status"><option value="draft">Draft</option><option value="published" selected>Published</option></select></div>
<p class="field-hint">Checkbox fields treat <code>yes</code>, <code>true</code> and <code>1</code> as checked; number fields accept comma decimals.</p>
<button class="site-action" type="submit">Import {data_rows} entries</button></form></section></section>"#,
        hidden = hidden(&state, &headers, &ctx),
        csv = web::escape(&csv)
    );
    Ok(page(
        &state,
        &headers,
        &ctx,
        "Import entries",
        &body,
        Some(id),
        StatusCode::OK,
    )
    .await)
}

async fn import_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let item = load_collection(&state.pool, ctx.workspace_id, id).await?;
    let definitions = fields_with_plugins(&state.pool, ctx.workspace_id, id).await?;
    let csv = value(&values, "csv");
    if csv.len() > CSV_MAX_INPUT {
        return Err(failure(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The CSV data is too large to import.",
        ));
    }
    let rows = parse_csv(csv).map_err(|message| {
        failure(
            StatusCode::BAD_REQUEST,
            &format!("The CSV could not be parsed: {message}"),
        )
    })?;
    if rows.len() < 2 {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "The CSV data is missing. Start the import again.",
        ));
    }
    let columns = rows[0].len();
    let pick = |name: &str| {
        value(&values, name)
            .parse::<usize>()
            .ok()
            .filter(|column| *column < columns)
    };
    let Some(title_column) = pick("map_title") else {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Choose which CSV column contains the entry title.",
        ));
    };
    let slug_column = pick("map_slug");
    let status = match value(&values, "status") {
        "published" => "published",
        _ => "draft",
    };
    let mapping: Vec<(&Field, usize)> = definitions
        .iter()
        .filter_map(|field| pick(&format!("map_{}", field.key)).map(|column| (field, column)))
        .collect();
    let mut tx = database(state.pool.begin().await)?;
    database(
        sqlx::query(&crate::db::sql(
            "SELECT id FROM content_types WHERE id = ? AND workspace_id = ? FOR UPDATE",
        ))
        .bind(id)
        .bind(ctx.workspace_id)
        .fetch_one(&mut *tx)
        .await,
    )?;
    let mut imported = 0usize;
    let mut skipped = 0usize;
    let mut errors: Vec<String> = Vec::new();
    let mut saved: Vec<(u64, String, String)> = Vec::new();
    for (index, row) in rows.iter().enumerate().skip(1) {
        if row.iter().all(|c| c.trim().is_empty()) {
            continue;
        }
        let line = index + 1;
        let mut entry = Values::new();
        entry.insert("title".into(), csv_cell(row, title_column).to_owned());
        entry.insert("status".into(), status.into());
        let slug_source = slug_column.map(|c| csv_cell(row, c)).unwrap_or_default();
        let slug = if slug_source.is_empty() {
            String::new()
        } else {
            permalinks::slugify(slug_source)
        };
        entry.insert("slug".into(), slug.clone());
        for (field, column) in &mapping {
            let cell = csv_cell(row, *column);
            let cell = match field.kind.as_str() {
                "boolean" => {
                    if matches!(
                        cell.to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "ja" | "x" | "on"
                    ) {
                        "true".to_owned()
                    } else {
                        String::new()
                    }
                }
                "number" if cell.contains(',') && !cell.contains('.') => cell.replace(',', "."),
                _ => cell.to_owned(),
            };
            entry.insert(format!("f_{}", field.key), cell);
        }
        let data = match validate_entry(&definitions, &entry, item.permalink_pattern.as_deref()) {
            Ok(data) => data,
            Err(error) => {
                skipped += 1;
                if errors.len() < 20 {
                    errors.push(format!("Row {line}: {error}"));
                }
                continue;
            }
        };
        let payload = serde_json::Value::Object(
            data.into_iter()
                .map(|(key, value)| (key, serde_json::Value::String(value)))
                .collect(),
        );
        let payload = super::plugins::transform(
            &state.pool,
            ctx.workspace_id,
            "content.before_save",
            payload,
        )
        .await;
        let data: Values = payload
            .as_object()
            .map(|object| {
                object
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
                    .collect()
            })
            .unwrap_or_default();
        let data = serde_json::to_string(&data).map_err(|_| {
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not save an imported entry.",
            )
        })?;
        let slug_base = if slug.is_empty() {
            value(&entry, "title")
        } else {
            &slug
        };
        let slug = database(permalinks::available_slug(&mut tx, id, slug_base).await)?;
        let entry_id = database(sqlx::query(&crate::db::sql("INSERT INTO content_entries (content_type_id, title, status, data, slug, created_at, updated_at) VALUES (?, ?, ?, ?, ?, UTC_TIMESTAMP(), UTC_TIMESTAMP())"))
            .bind(id).bind(value(&entry, "title").trim()).bind(status).bind(data).bind(&slug).execute(&mut *tx).await)?.last_insert_id();
        saved.push((entry_id, value(&entry, "title").trim().to_owned(), slug));
        imported += 1;
    }
    database(tx.commit().await)?;
    for (entry_id, title, slug) in &saved {
        let _ = super::plugins::transform(
            &state.pool,
            ctx.workspace_id,
            "content.after_save",
            serde_json::json!({
                "id": entry_id,
                "title": title,
                "status": status,
                "slug": slug,
            }),
        )
        .await;
    }
    let name = web::escape(&item.name);
    let summary = if imported == 1 {
        "1 entry imported".to_owned()
    } else {
        format!("{imported} entries imported")
    };
    let skipped_html = if skipped == 0 {
        String::new()
    } else {
        let list = errors
            .iter()
            .map(|error| format!("<li>{}</li>", web::escape(error)))
            .collect::<String>();
        let more = if skipped > errors.len() {
            format!("<li>… and {} more rows.</li>", skipped - errors.len())
        } else {
            String::new()
        };
        format!(
            r#"<div class="mt-5 rounded-md border border-amber-200 bg-amber-50 px-4 py-3"><p class="mb-2 font-semibold text-amber-900">{skipped} rows were skipped:</p><ul class="list-disc pl-5 text-sm text-amber-900">{list}{more}</ul></div>"#
        )
    };
    let body = format!(
        r#"<section class="w-full"><div class="mb-6"><p class="mb-2 text-xs font-bold tracking-[.12em] text-slate-500">COLLECTION ENTRIES</p><h1>Import into {name}</h1></div>
<section class="card"><div class="collection-panel-heading"><span class="collection-panel-icon"><svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><path d="m5 13 4 4L19 7"/></svg></span><div><h2>Import complete</h2><p>{summary}.</p></div></div>{skipped_html}
<div class="mt-6 flex flex-wrap gap-3"><a class="site-action" href="/ord-manage/content-types/{id}/entries">View entries</a><a class="inline-flex items-center gap-2 rounded-md border border-slate-200 px-4 py-3 text-sm font-semibold text-slate-600 no-underline transition-colors hover:border-slate-300" href="/ord-manage/content-types/{id}/import">Import more</a></div></section></section>"#
    );
    Ok(page(
        &state,
        &headers,
        &ctx,
        "Import complete",
        &body,
        Some(id),
        StatusCode::OK,
    )
    .await)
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
            group: String::new(),
            section: String::new(),
            hint: String::new(),
            preview: String::new(),
            editor_assets: Vec::new(),
            config: String::new(),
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
    fn ai_duplicates_are_checked_against_batch_and_existing_titles() {
        let entry = |title: &str| Values::from([("title".into(), title.into())]);
        assert!(ai_duplicate_titles(
            &[entry("Bakkerij Buiten")],
            &["bakkerij-buiten".into()]
        ));
        assert!(ai_duplicate_titles(
            &[entry("Bakkerij Buiten"), entry("BAKKERIJ  BUITEN")],
            &[]
        ));
        assert!(!ai_duplicate_titles(
            &[entry("Bakkerij Buiten"), entry("Bakkerij Centrum")],
            &[]
        ));
    }

    #[test]
    fn field_keys_are_generated_from_labels_with_valid_boundaries() {
        for (label, expected) in [
            ("Cover", "cover"),
            ("Cover image", "cover_image"),
            ("  Cover / Image! ", "cover_image"),
            ("2026 cover", "field_2026_cover"),
            ("\u{5c01}\u{9762}", "field"),
        ] {
            let key = automatic_field_key(label);
            assert_eq!(key, expected);
            assert!(valid_key(&key, b'_'));
        }
        for label in ["A".repeat(100), format!("{} image", "x".repeat(63))] {
            let key = automatic_field_key(&label);
            assert!(valid_key(&key, b'_'));
            assert!(!key.ends_with('_'));
        }
    }

    #[test]
    fn collection_settings_validate_identity_and_escape_form_values() {
        assert!(collection_identity_error("Categories", "categories").is_none());
        assert!(collection_identity_error("", "categories").is_some());
        assert!(collection_identity_error("Bad\nname", "categories").is_some());
        assert!(collection_identity_error("Categories", "0categories").is_some());
        assert!(collection_identity_error("Categories", "Categories").is_some());
        let item = Collection {
            id: 7,
            workspace_id: 2,
            permalink_pattern: None,
            permalink_slash: false,
            name: "Fish & Chips".into(),
            slug: "fish-chips".into(),
            description: String::new(),
            theme: None,
            icon: "News01Icon".into(),
            list_columns: Vec::new(),
        };
        let html = collection_settings_form(&item, "csrf");
        assert!(html.contains(r#"action="/ord-manage/content-types/7/settings""#));
        assert!(html.contains(r#"value="Fish &amp; Chips""#));
        assert!(html.contains(r#"value="fish-chips""#));
        assert!(html.contains("post-fish-chips.html"));
        assert!(html.contains(r#"name="icon" value="News01Icon""#));
        assert!(html.contains("data-icon-picker"));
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
                validate_entry(&[field(kind)], &values(good), None).is_ok(),
                "{kind}"
            );
            assert!(
                validate_entry(&[field(kind)], &values(bad), None).is_err(),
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
        assert!(validate_entry(&[required], &values("  "), None).is_err());
        assert!(validate_entry(&[field("text")], &values(&"x".repeat(501)), None).is_err());
        assert!(validate_entry(&[field("long_text")], &values(&"x".repeat(10001)), None).is_err());
        let mut unknown = values("valid");
        unknown.insert("f_unknown".into(), "value".into());
        assert!(validate_entry(&[field("text")], &unknown, None).is_err());
        for good in [
            "",
            "[]",
            r#"[{"type":"text","html":"<p>Hi</p>"},{"type":"heading","level":"h3","text":"Title"},{"type":"divider"}]"#,
            r#"[{"type":"image","url":"/uploads/a.jpg","alt":"a"},{"type":"button","label":"Go","url":"https://example.com"}]"#,
        ] {
            assert!(
                validate_entry(&[field("blocks")], &values(good), None).is_ok(),
                "{good}"
            );
        }
        for bad in [
            "not json",
            r#"[{"type":"nope"}]"#,
            r#"[{"type":"heading","text":"x","hack":"y"}]"#,
            r#"[{"type":"button","label":"x","url":"javascript:alert(1)"}]"#,
            r#"[{"type":"text","html":"<p>x</p>","extra":"y"}]"#,
        ] {
            assert!(
                validate_entry(&[field("blocks")], &values(bad), None).is_err(),
                "{bad}"
            );
        }
        let mut required_blocks = field("blocks");
        required_blocks.required = true;
        assert!(
            validate_entry(&[required_blocks], &values("[]"), None).is_err(),
            "required blocks reject an empty list"
        );
    }

    #[test]
    fn form_blocks_preserve_selected_ids_without_accepting_extra_data() {
        let input = r#"[{"type":"form","form_id":"42"}]"#;
        assert!(valid_blocks(input, &[]));
        let saved: serde_json::Value = serde_json::from_str(&stored_blocks(input, &[])).unwrap();
        assert_eq!(saved[0]["form_id"], "42");
        for invalid in [
            r#"[{"type":"form","form_id":"0"}]"#,
            r#"[{"type":"form","form_id":"<script>"}]"#,
            r#"[{"type":"form","form_id":"42","workspace_id":"7"}]"#,
        ] {
            assert!(!valid_blocks(invalid, &[]));
        }
    }

    #[test]
    fn rich_text_preserves_blank_links_across_saves() {
        let input = r#"<p target="_blank"><a href="/news" target="_blank" rel="opener" onclick="bad()">News</a><a href="/home">Home</a><a href="javascript:bad()" target="frame">Bad</a></p>"#;
        let save = |html| {
            validate_entry(&[field("rich_text")], &values(html), None).unwrap()["custom"].clone()
        };
        let saved = save(input);
        assert!(saved.contains(r#"<a href="/news" target="_blank" rel="noopener noreferrer">"#));
        assert_eq!(saved.matches("target=").count(), 1);
        assert!(!saved.contains("onclick"));
        assert!(!saved.contains("javascript:"));
        assert_eq!(save(&saved), saved);
    }

    #[test]
    fn rich_text_preserves_blank_links_in_blocks_and_repeaters() {
        let mut blocks = field("blocks");
        blocks.config = r#"{"blocks":[{"type":"cards","label":"Cards","fields":[
            {"key":"body","label":"Body","kind":"rich_text"},
            {"key":"items","label":"Items","kind":"repeater","fields":[
                {"key":"body","label":"Body","kind":"rich_text"}
            ]}
        ]}]}"#
            .into();
        let link = r#"<a href="https://example.com" target="_blank">Go</a>"#;
        let input = serde_json::json!([
            {"type": "text", "html": link},
            {"type": "cards", "body": link, "items": [{"body": link}]}
        ]);
        let saved = validate_entry(&[blocks], &values(&input.to_string()), None).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&saved["custom"]).unwrap();
        let expected =
            r#"<a href="https://example.com" target="_blank" rel="noopener noreferrer">Go</a>"#;
        assert_eq!(parsed[0]["html"], expected);
        assert_eq!(parsed[1]["body"], expected);
        assert_eq!(parsed[1]["items"][0]["body"], expected);
    }

    #[test]
    fn stored_blocks_sanitize_and_normalize() {
        let stored = field_stored_value(
            "blocks",
            r#"[{"type":"text","html":"<p>Hi<script>alert(1)</script></p>"},{"type":"heading","text":"T"},{"type":"image","url":"/uploads/a.jpg","alt":"a","hack":"x"}]"#,
            &[],
        );
        let parsed: serde_json::Value = serde_json::from_str(&stored).unwrap();
        assert_eq!(parsed[0]["html"], "<p>Hi</p>");
        assert_eq!(parsed[1]["level"], "h2");
        assert!(parsed[2].get("hack").is_none());
        assert_eq!(stored_blocks("not json", &[]), "[]");
    }

    #[test]
    fn custom_block_defs_validate_and_store() {
        let config = r#"{"blocks":[{"type":"cta-banner","label":"CTA banner","fields":[{"key":"heading","label":"Heading","kind":"text"},{"key":"body","label":"Body","kind":"rich_text"},{"key":"cta","label":"Link","kind":"link"},{"key":"links","label":"Links","kind":"repeater","fields":[{"key":"label","label":"Label","kind":"text"},{"key":"url","label":"URL","kind":"url"},{"key":"cta","label":"Item link","kind":"link"}]}]}]}"#;
        let defs = parse_blocks_config(config).unwrap();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].fields.len(), 4);
        assert_eq!(defs[0].fields[3].fields.len(), 3);

        let valid = r#"[{"type":"cta-banner","heading":"Hi","body":"<p>x</p>","cta_label":"Lees","cta_url":"https://x.nl","cta_target":"_blank","links":[{"label":"A","url":"https://a.nl","cta_url":"https://b.nl","cta_target":"_self"}]}]"#;
        assert!(valid_blocks(valid, &defs));
        assert!(!valid_blocks(valid, &[]), "unknown type without defs");
        assert!(
            !valid_blocks(r#"[{"type":"cta-banner","cta":"x"}]"#, &defs),
            "link key itself stores nothing"
        );
        assert!(
            !valid_blocks(r#"[{"type":"cta-banner","cta_target":"_top"}]"#, &defs),
            "bad link target rejected"
        );
        assert!(
            !valid_blocks(
                r#"[{"type":"cta-banner","links":[{"cta_url":"javascript:x"}]}]"#,
                &defs
            ),
            "bad repeater link url rejected"
        );
        assert!(
            !valid_blocks(r#"[{"type":"cta-banner","bad":"x"}]"#, &defs),
            "undeclared key rejected"
        );
        assert!(
            !valid_blocks(
                r#"[{"type":"cta-banner","links":[{"label":"A","extra":"x"}]}]"#,
                &defs
            ),
            "undeclared repeater key rejected"
        );

        let stored = stored_blocks(
            r#"[{"type":"cta-banner","heading":"Hi","body":"<p>a<script></script></p>","cta_label":"Lees","cta_url":"https://x.nl","cta_target":"_blank","links":[{"label":"A","url":"https://a.nl","cta_label":"B","cta_url":"https://b.nl","drop":"x"}],"drop":"x"}]"#,
            &defs,
        );
        let parsed: serde_json::Value = serde_json::from_str(&stored).unwrap();
        assert_eq!(parsed[0]["body"], "<p>a</p>");
        assert_eq!(parsed[0]["cta_label"], "Lees");
        assert_eq!(parsed[0]["cta_target"], "_blank");
        assert_eq!(parsed[0]["links"][0]["url"], "https://a.nl");
        assert_eq!(parsed[0]["links"][0]["cta_url"], "https://b.nl");
        assert!(parsed[0]["links"][0].get("cta_target").is_none());
        assert!(parsed[0]["links"][0].get("drop").is_none());
        assert!(parsed[0].get("drop").is_none());

        // Config rejected: bad slugs, shadowing built-ins, duplicate keys.
        assert!(
            parse_blocks_config(r#"{"blocks":[{"type":"text","label":"x","fields":[]}]}"#).is_err()
        );
        assert!(
            parse_blocks_config(r#"{"blocks":[{"type":"Bad","label":"x","fields":[]}]}"#).is_err()
        );
        assert!(parse_blocks_config(
            r#"{"blocks":[{"type":"a","label":"a","fields":[{"key":"f","label":"f","kind":"repeater","fields":[{"key":"g","label":"g","kind":"repeater","fields":[]}]}]}]}"#
        )
        .is_err());
        assert!(parse_blocks_config("[]").is_err());
    }

    #[test]
    fn legacy_link_pairs_merge_into_link_fields() {
        let config = r#"{"blocks":[{"type":"text-image","label":"Text and image","fields":[{"key":"heading","label":"Heading","kind":"text"},{"key":"link_label","label":"Link label","kind":"text"},{"key":"link_url","label":"Link URL","kind":"url"},{"key":"link_target","label":"Link target","kind":"text"},{"key":"image","label":"Image","kind":"media"}]}]}"#;
        let defs = parse_blocks_config(config).unwrap();
        assert_eq!(defs[0].fields.len(), 3);
        assert_eq!(defs[0].fields[1].key, "link");
        assert_eq!(defs[0].fields[1].label, "Link");
        assert_eq!(defs[0].fields[1].kind, "link");
        let markup = block_templates("", &defs);
        assert!(markup.contains("data-sub-link=\"link\""));
        assert!(!markup.contains("type=\"url\" data-block-field=\"link_url\""));
        assert!(valid_blocks(
            r#"[{"type":"text-image","link_label":"Read more","link_url":"https://example.nl","link_target":"_self"}]"#,
            &defs
        ));
    }

    #[test]
    fn csv_parsing_handles_delimiters_quotes_and_newlines() {
        let rows =
            parse_csv("title,adres\nLady Cakery,\"Baker, Street 1\"\nDuo,\"line\nbreak\"").unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], vec!["title", "adres"]);
        assert_eq!(rows[1][1], "Baker, Street 1");
        assert_eq!(rows[2][1], "line\nbreak");

        // Semicolon delimiter auto-detected; "" escape inside quoted cell.
        let rows = parse_csv("a;b\n\"x\"\"y\";z").unwrap();
        assert_eq!(rows[1], vec!["x\"y", "z"]);

        // Tab delimiter + CRLF + BOM.
        let rows = parse_csv("\u{feff}a\tb\r\n1\t2\r\n").unwrap();
        assert_eq!(rows[1], vec!["1", "2"]);

        // Trailing empty line does not add a row.
        assert_eq!(parse_csv("a\n1\n").unwrap().len(), 2);

        assert!(parse_csv("").is_err());
        assert!(parse_csv("a\n\"unterminated").is_err());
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
            permalink_slash: false,
            name: "Posts".into(),
            slug: "posts".into(),
            description: String::new(),
            theme: None,
            icon: String::new(),
            list_columns: Vec::new(),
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
    fn entry_column_values_follow_field_kinds() {
        assert_eq!(entry_column_value("boolean", "true"), "Yes");
        assert_eq!(entry_column_value("boolean", "false"), "No");
        assert!(entry_column_value("text", "Almere").contains("Almere"));
        assert!(entry_column_value("text", "<b>x</b>").contains("&lt;b&gt;"));
        assert!(entry_column_value("text", "").contains("&mdash;"));
        assert!(entry_column_value("media", "/uploads/logo.png").contains("<img"));
        assert!(entry_column_value("media", "https://evil.example/x.png").contains("&mdash;"));
        assert_eq!(entry_column_value("number", "12.5"), "12.5");
        let long = "x".repeat(200);
        assert!(entry_column_value("text", &long).ends_with("…"));
    }

    #[test]
    fn published_permalink_actions_are_in_the_sidebar() {
        let item = Collection {
            id: 1,
            workspace_id: 1,
            permalink_pattern: Some("/post/{slug}".into()),
            permalink_slash: false,
            name: "Posts".into(),
            slug: "posts".into(),
            description: String::new(),
            theme: None,
            icon: String::new(),
            list_columns: Vec::new(),
        };
        let mut input = values("test");
        input.insert("slug".into(), "entry-1".into());
        input.insert("status".into(), "published".into());
        let links = permalink_links(&item, &input, true);
        let html = entry_form(
            &item,
            &[],
            &input,
            "",
            Some(1),
            None,
            ("", &links),
            &[],
            ("", "", ""),
            &[],
        );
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
    fn plugin_editor_assets_are_emitted_next_to_the_plugin_card() {
        let item = Collection {
            id: 1,
            workspace_id: 1,
            permalink_pattern: None,
            permalink_slash: false,
            name: "Posts".into(),
            slug: "posts".into(),
            description: String::new(),
            theme: None,
            icon: String::new(),
            list_columns: Vec::new(),
        };
        let mut field = field("text");
        field.group = "Ord SEO".into();
        field.editor_assets = vec![
            "/plugins/ord-seo/assets/editor.css".into(),
            "/plugins/ord-seo/assets/editor.js".into(),
        ];
        let html = entry_form(
            &item,
            &[field],
            &values("test"),
            "",
            Some(1),
            None,
            ("", ""),
            &[],
            ("", "", ""),
            &[],
        );
        assert_eq!(html.matches("/plugins/ord-seo/assets/").count(), 2);
        assert!(
            html.contains(r#"<link rel="stylesheet" href="/plugins/ord-seo/assets/editor.css">"#)
        );
        assert!(
            html.contains(r#"<script src="/plugins/ord-seo/assets/editor.js" defer></script>"#)
        );
    }

    #[test]
    fn entry_save_feedback_and_delete_confirmation_are_safe() {
        let item = Collection {
            id: 1,
            workspace_id: 1,
            permalink_pattern: None,
            permalink_slash: false,
            name: "Posts".into(),
            slug: "posts".into(),
            description: String::new(),
            theme: None,
            icon: String::new(),
            list_columns: Vec::new(),
        };
        let html = entry_form(
            &item,
            &[],
            &Values::new(),
            "",
            Some(2),
            Some(EntryFeedback::Saved),
            ("", ""),
            &[],
            ("", "", ""),
            &[],
        );
        assert!(html.contains("role=\"status\">Entry saved."));
        assert!(html.contains("href=\"/ord-manage/content-types/1/entries/2/delete\""));
        assert!(
            !entry_form(
                &item,
                &[],
                &Values::new(),
                "",
                None,
                None,
                ("", ""),
                &[],
                ("", "", ""),
                &[]
            )
            .contains("Move to Trash</a>")
        );
        let confirm = delete_confirmation(&item, 2, "<script>alert(1)</script>", "test-token");
        assert!(!confirm.contains("<script>"));
        assert!(confirm.contains("&lt;script&gt;"));
        assert!(confirm.contains("method=\"post\""));
        assert!(confirm.contains("name=\"confirm\" value=\"delete\""));
        assert!(confirm.contains("Move to Trash"));
        assert!(confirm.contains("restore this entry as a draft"));
        assert!(!confirm.contains("cannot be undone"));
        assert!(confirm.contains("href=\"/ord-manage/content-types/1/entries/2/edit\">Cancel"));
        let purge = purge_entry_confirmation(&item, 2, "<script>alert(1)</script>", "test-token");
        assert!(!purge.contains("<script>"));
        assert!(purge.contains("&lt;script&gt;"));
        assert!(purge.contains("Delete entry permanently?"));
        assert!(purge.contains("cannot be undone"));
        assert!(purge.contains("name=\"confirm\" value=\"delete\""));
        assert!(purge.contains("action=\"/ord-manage/content-types/1/entries/2/delete\""));
        assert!(purge.contains("href=\"/ord-manage/content-types/1/entries?view=trash\">Cancel"));
    }

    #[test]
    fn entry_selection_validates_every_id_without_silent_truncation() {
        let mut selection = Values::from([
            ("csrf".into(), "token".into()),
            ("workspace_id".into(), "1".into()),
            ("status".into(), "trash".into()),
        ]);
        assert!(selected_entry_ids(&selection).is_err());
        for id in 1..=250 {
            selection.insert(format!("entry_{id}"), "1".into());
        }
        assert_eq!(
            selected_entry_ids(&selection).unwrap(),
            (1..=250).collect::<Vec<_>>()
        );
        for (key, value) in [
            ("entry_bad", "1"),
            ("entry_0", "1"),
            ("entry_01", "1"),
            ("entry_18446744073709551616", "1"),
            ("entry_999", "0"),
            ("unexpected", "1"),
        ] {
            selection.insert(key.into(), value.into());
            assert!(selected_entry_ids(&selection).is_err(), "{key}");
            selection.remove(key);
        }
    }

    #[test]
    fn trash_and_active_views_offer_separate_bulk_actions() {
        let active = entry_bulk_actions(false);
        assert!(active.contains("value=\"trash\""));
        assert!(active.contains("Move to Trash"));
        assert!(active.contains("value=\"published\""));
        assert!(!active.contains("value=\"restore\""));
        let trash = entry_bulk_actions(true);
        assert!(trash.contains("value=\"restore\""));
        assert!(trash.contains("Restore selected"));
        assert!(trash.contains("value=\"purge\""));
        assert!(trash.contains("Delete permanently"));
        assert!(!trash.contains("value=\"published\""));
        assert!(!trash.contains("value=\"trash\""));
    }

    #[test]
    fn entries_status_filter_only_accepts_active_statuses() {
        assert_eq!(status_filter(false, "published"), "published");
        assert_eq!(status_filter(false, "draft"), "draft");
        assert_eq!(status_filter(false, ""), "");
        assert_eq!(status_filter(false, "trash"), "");
        assert_eq!(status_filter(false, "published' OR 1=1"), "");
        // The Trash view already filters on its own status.
        assert_eq!(status_filter(true, "published"), "");
        assert_eq!(status_filter(true, "draft"), "");
    }

    #[test]
    fn escapes_editor_values_and_collection_names() {
        let malicious = "\"><script>alert(1)</script>";
        let item = Collection {
            id: 1,
            workspace_id: 1,
            permalink_pattern: None,
            permalink_slash: false,
            name: malicious.into(),
            slug: "posts".into(),
            description: "".into(),
            theme: None,
            icon: String::new(),
            list_columns: Vec::new(),
        };
        let html = entry_form(
            &item,
            &[field("long_text")],
            &values(malicious),
            "",
            None,
            Some(EntryFeedback::Error(malicious)),
            ("", ""),
            &[],
            ("", "", ""),
            &[],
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
                ("", ""),
                &[],
                ("", "", ""),
                &[]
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

    async fn test_owners(pool: &MySqlPool) -> Vec<(u64, u64, String, String)> {
        let mut owners = Vec::new();
        for _ in 0..2 {
            let session = super::super::new_token();
            let csrf = super::super::new_token();
            let name = format!("ico_{}", &session[..16]);
            let user = sqlx::query(&crate::db::sql(
                "INSERT INTO users (username, email, password_hash, registered_at) VALUES (?, ?, 'unused', UTC_TIMESTAMP())",
            )).bind(&name).bind(format!("{name}@example.test")).execute(pool).await.unwrap().last_insert_id();
            let site = sqlx::query(&crate::db::sql(
                "INSERT INTO workspaces (owner_id, domain, site_title, timezone, site_language, created_at) VALUES (?, ?, 'Icons', 'UTC', 'en', UTC_TIMESTAMP())",
            )).bind(user).bind(format!("{name}.test")).execute(pool).await.unwrap().last_insert_id();
            sqlx::query(&crate::db::sql(
                "UPDATE users SET current_workspace_id = ? WHERE id = ?",
            ))
            .bind(site)
            .bind(user)
            .execute(pool)
            .await
            .unwrap();
            sqlx::query(&crate::db::sql(
                "INSERT INTO sessions (token_hash, user_id, expires_at) VALUES (?, ?, TIMESTAMPADD(HOUR, 1, UTC_TIMESTAMP()))",
            )).bind(super::super::token_hash(&session)).bind(user).execute(pool).await.unwrap();
            owners.push((
                user,
                site,
                format!("ord_session={session}; __Host-ord_csrf={csrf}"),
                csrf,
            ));
        }
        owners
    }

    #[test]
    fn relation_form_accepts_optional_multiple_and_legacy_links() {
        let mut values = Values::new();
        assert!(relation_ids(&values).unwrap().is_empty());
        values.insert("relation_id".into(), "8".into());
        assert_eq!(relation_ids(&values).unwrap(), BTreeSet::from([8]));
        values.insert("link_target_8".into(), "1".into());
        values.insert("link_target_2".into(), "1".into());
        assert_eq!(relation_ids(&values).unwrap(), BTreeSet::from([2, 8]));
        for (key, flag) in [
            ("link_target_0", "1"),
            ("link_target_3", "0"),
            ("link_target_bad", "1"),
        ] {
            let invalid = Values::from([(key.to_owned(), flag.to_owned())]);
            assert!(relation_ids(&invalid).is_err());
        }
    }

    #[tokio::test]
    #[ignore = "requires a dedicated disposable TEST_DATABASE_URL ending in _test"]
    async fn mysql_business_import_relations() {
        let url = std::env::var("TEST_DATABASE_URL").unwrap();
        assert!(url::Url::parse(&url).unwrap().path().ends_with("_test"));
        crate::db::set_prefix("ord_link_test_".into());
        let pool = MySqlPool::connect(&url).await.unwrap();
        super::super::initialize(&pool).await.unwrap();
        let app = super::super::router(pool.clone(), true).await.unwrap();
        let owners = test_owners(&pool).await;
        let (user, site, cookies, csrf) = &owners[0];
        let form = "application/x-www-form-urlencoded";
        sqlx::query(&crate::db::sql(
            "UPDATE workspaces SET theme = 'almeredirect' WHERE id = ?",
        ))
        .bind(site)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(&crate::db::sql("INSERT INTO workspace_plugins (workspace_id, plugin_id, active) VALUES (?, 'business-importer', 1)"))
            .bind(site).execute(&pool).await.unwrap();
        let companies = sqlx::query(&crate::db::sql(
            "INSERT INTO content_types (workspace_id, name, slug, description, permalink_pattern, created_at) VALUES (?, 'Bedrijven', 'companies', '', '/bedrijf/{slug}', UTC_TIMESTAMP())"
        )).bind(site).execute(&pool).await.unwrap().last_insert_id();
        let mut targets = Vec::new();
        for (_, workspace, _, _) in &owners {
            let categories = sqlx::query(&crate::db::sql(
                "INSERT INTO content_types (workspace_id, name, slug, description, permalink_pattern, permalink_slash, created_at) VALUES (?, 'Categorieën', 'categories', '', '/categorie/{slug}', 1, UTC_TIMESTAMP())"
            )).bind(workspace).execute(&pool).await.unwrap().last_insert_id();
            for (slug, status) in [
                ("taxibedrijven", "published"),
                ("slagers", "published"),
                ("draft", "draft"),
            ] {
                targets.push(sqlx::query(&crate::db::sql(
                    "INSERT INTO content_entries (content_type_id, title, slug, status, data, created_at, updated_at) VALUES (?, ?, ?, ?, '{}', UTC_TIMESTAMP(), UTC_TIMESTAMP())"
                )).bind(categories).bind(slug).bind(slug).bind(status).execute(&pool).await.unwrap().last_insert_id());
            }
        }
        let taxi = targets[0];
        let second = targets[1];
        // Simulate an existing installation with a single-category primary key.
        sqlx::query(&crate::db::sql(
            "ALTER TABLE content_entry_relations DROP PRIMARY KEY, ADD PRIMARY KEY (entry_id)",
        ))
        .execute(&pool)
        .await
        .unwrap();
        let original = sqlx::query(&crate::db::sql("INSERT INTO content_entries (content_type_id,title,slug,status,data,created_at,updated_at) VALUES (?, 'Old company', 'old-company', 'draft', '{}', UTC_TIMESTAMP(), UTC_TIMESTAMP())"))
            .bind(companies).execute(&pool).await.unwrap().last_insert_id();
        sqlx::query(&crate::db::sql(
            "INSERT INTO content_entry_relations (entry_id, target_id) VALUES (?, ?)",
        ))
        .bind(original)
        .bind(taxi)
        .execute(&pool)
        .await
        .unwrap();
        initialize(&pool).await.unwrap();
        initialize(&pool).await.unwrap();
        assert_eq!(
            linked_targets(&pool, original).await.unwrap(),
            BTreeSet::from([taxi])
        );
        let batch = super::super::new_token();
        let payload = serde_json::json!({"state":"ready","category":"taxibedrijven","district":"Almere Buiten","notes":[],
            "businesses":[{"name":"Taxi Test","source_id":"node/1","facts":{},"sources":[],"notes":[],"pdok_verified":false,"website_checked":false,"duplicate":false},
            {"name":"Bus Test","source_id":"node/2","facts":{},"sources":[],"notes":[],"pdok_verified":false,"website_checked":false,"duplicate":false}]});
        sqlx::query(&crate::db::sql("INSERT INTO business_import_batches (id,workspace_id,user_id,content_type_id,payload,created_at) VALUES (?,?,?,?,?,UTC_TIMESTAMP())"))
            .bind(&batch).bind(site).bind(user).bind(companies).bind(payload.to_string()).execute(&pool).await.unwrap();
        let path = format!("/ord-manage/plugins/business-importer/batches/{batch}");
        let (status, _, preview) = request(&app, "GET", &path, "", cookies, form).await;
        assert_eq!(status, StatusCode::OK);
        assert!(preview.contains("<summary>Categorieën</summary>"));
        for id in [taxi, second] {
            assert_eq!(
                preview
                    .matches(&format!(r#"type="checkbox" name="link_target_{id}""#))
                    .count(),
                1
            );
        }
        for id in &targets[2..] {
            assert!(!preview.contains(&format!(r#"name="link_target_{id}""#)));
        }
        let hidden = format!("csrf={csrf}&workspace_id={site}");
        let save = format!("{path}/save");
        for (target, expected) in [
            (targets[3], StatusCode::BAD_REQUEST),
            (targets[2], StatusCode::BAD_REQUEST),
            (second, StatusCode::SEE_OTHER),
        ] {
            let body = format!(
                "{hidden}&selected_0=1&selected_1=1&reviewed=1&link_target_{taxi}=1&link_target_{target}=1"
            );
            assert_eq!(
                request(&app, "POST", &save, &body, cookies, form).await.0,
                expected
            );
        }
        let entries = sqlx::query_scalar::<_, u64>(&crate::db::sql(
            "SELECT id FROM content_entries WHERE content_type_id = ? AND status = 'draft' AND id <> ? ORDER BY title DESC",
        )).bind(companies).bind(original).fetch_all(&pool).await.unwrap();
        assert_eq!(entries.len(), 2);
        let both = BTreeSet::from([taxi, second]);
        for id in &entries {
            assert_eq!(linked_targets(&pool, *id).await.unwrap(), both);
        }
        let entry = entries[0];
        let edit = format!("/ord-manage/content-types/{companies}/entries/{entry}/edit");
        let (_, _, editor) = request(&app, "GET", &edit, "", cookies, form).await;
        for id in &both {
            assert!(editor.contains(&format!(r#"name="link_target_{id}" value="1" checked"#)));
        }
        let category = format!("/sites/{site}/categorie/taxibedrijven/");
        assert!(
            request(&app, "GET", &category, "", cookies, form)
                .await
                .2
                .contains("Nog geen bedrijven gevonden")
        );
        sqlx::query(&crate::db::sql(
            "UPDATE content_entries SET title = 'Taxi services' WHERE id = ?",
        ))
        .bind(taxi)
        .execute(&pool)
        .await
        .unwrap();
        let category2 = format!("/sites/{site}/categorie/slagers/");
        let update = format!("{hidden}&title=Taxi+Test&status=published&template=&relation_id=");
        let invalid = format!("{update}&link_target_{taxi}=1&link_target_{}=1", targets[3]);
        assert_eq!(
            request(&app, "POST", &edit, &invalid, cookies, form)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(linked_targets(&pool, entry).await.unwrap(), both);
        let publish = format!("{update}&link_target_{taxi}=1&link_target_{second}=1");
        assert_eq!(
            request(&app, "POST", &edit, &publish, cookies, form)
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        for url in [&category, &category2] {
            let (status, _, html) = request(&app, "GET", url, "", cookies, form).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(html.matches(r#"data-entry="taxi-test""#).count(), 1);
            assert!(!html.contains(r#"data-entry="bus-test""#));
        }
        let remove_second = format!("{update}&link_target_{taxi}=1");
        assert_eq!(
            request(&app, "POST", &edit, &remove_second, cookies, form)
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            linked_targets(&pool, entry).await.unwrap(),
            BTreeSet::from([taxi])
        );
        assert_eq!(linked_targets(&pool, entries[1]).await.unwrap(), both);
        assert!(
            !request(&app, "GET", &category2, "", cookies, form)
                .await
                .2
                .contains(r#"data-entry="taxi-test""#)
        );
        // An ordinary update without a picker must also preserve the original link.
        for (change, visible) in [
            (String::new(), true),
            (format!("&relation_id={}", targets[1]), false),
            (format!("&relation_id={taxi}"), true),
            ("&relation_id=".to_owned(), false),
        ] {
            let body = format!("{hidden}&title=Taxi+Test&status=published{change}");
            assert_eq!(
                request(&app, "POST", &edit, &body, cookies, form).await.0,
                StatusCode::SEE_OTHER
            );
            let (status, _, page) = request(&app, "GET", &category, "", cookies, form).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(page.contains(r#"data-entry="taxi-test""#), visible);
        }
    }

    #[tokio::test]
    #[ignore = "requires a dedicated disposable TEST_DATABASE_URL ending in _test"]
    async fn mysql_content_type_icons_are_persisted_and_workspace_scoped() {
        let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required");
        assert!(url::Url::parse(&url).unwrap().path().ends_with("_test"));
        crate::db::set_prefix("ord_icon_test_".into());
        let pool = MySqlPoolOptions::new().connect(&url).await.unwrap();
        super::super::initialize(&pool).await.unwrap();
        initialize(&pool).await.unwrap();
        let app = super::super::router(pool.clone(), true).await.unwrap();
        let form = "application/x-www-form-urlencoded";
        let owners = test_owners(&pool).await;
        let (_, site, cookies, csrf) = &owners[0];
        let settings = format!("csrf={csrf}&workspace_id={site}&name=Articles&slug=articles");
        let (status, headers, _) = request(
            &app,
            "POST",
            "/ord-manage/content-types/new",
            &format!("{settings}&icon=News01Icon"),
            cookies,
            form,
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let path = headers[header::LOCATION].to_str().unwrap();
        let id = path.rsplit('/').next().unwrap().parse().unwrap();
        assert_eq!(
            load_collection(&pool, *site, id).await.unwrap().icon,
            "News01Icon"
        );
        let (_, _, html) = request(&app, "GET", path, "", cookies, form).await;
        assert!(html.contains(r#"name="icon" value="News01Icon""#));
        assert!(html.contains(&super::super::icons::svg("News01Icon")));
        let edit = format!("{path}/settings");
        for invalid in ["NotARealIcon", "%22%3E%3Csvg+onload%3Dalert%281%29%3E"] {
            assert_eq!(
                request(
                    &app,
                    "POST",
                    &edit,
                    &format!("{settings}&icon={invalid}"),
                    cookies,
                    form
                )
                .await
                .0,
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(
            load_collection(&pool, *site, id).await.unwrap().icon,
            "News01Icon"
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &edit,
                &format!("{settings}&icon=Briefcase01Icon"),
                cookies,
                form
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            load_collection(&pool, *site, id).await.unwrap().icon,
            "Briefcase01Icon"
        );
        // Legacy form posts that omit icon must preserve the current selection.
        assert_eq!(
            request(&app, "POST", &edit, &settings, cookies, form)
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            load_collection(&pool, *site, id).await.unwrap().icon,
            "Briefcase01Icon"
        );
        let (_, _, html) =
            request(&app, "GET", "/ord-manage/content-types", "", cookies, form).await;
        assert!(html.contains(&super::super::icons::svg("Briefcase01Icon")));
        let (_, foreign_site, foreign_cookies, foreign_csrf) = &owners[1];
        assert_eq!(request(&app, "POST", &edit,
            &format!("csrf={foreign_csrf}&workspace_id={foreign_site}&name=Articles&slug=articles&icon=News01Icon"),
            foreign_cookies, form).await.0, StatusCode::NOT_FOUND);
        assert_eq!(
            request(
                &app,
                "POST",
                &edit,
                &format!("workspace_id={site}&name=Articles&slug=articles&icon=News01Icon"),
                cookies,
                form
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            load_collection(&pool, *site, id).await.unwrap().icon,
            "Briefcase01Icon"
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &edit,
                &format!("{settings}&icon="),
                cookies,
                form
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(load_collection(&pool, *site, id).await.unwrap().icon, "");
        assert_eq!(sidebar_navigation(&pool, *site).await.unwrap()[0].2, "");
        for (user, _, _, _) in owners {
            sqlx::query(&crate::db::sql("DELETE FROM users WHERE id = ?"))
                .bind(user)
                .execute(&pool)
                .await
                .unwrap();
        }
        pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires a dedicated disposable TEST_DATABASE_URL ending in _test"]
    async fn mysql_entry_trash_restore_and_bulk_isolation() {
        let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required");
        assert!(url::Url::parse(&url).unwrap().path().ends_with("_test"));
        crate::db::set_prefix("ord_entry_trash_test_".into());
        let pool = MySqlPoolOptions::new().connect(&url).await.unwrap();
        super::super::initialize(&pool).await.unwrap();
        let app = super::super::router(pool.clone(), true).await.unwrap();
        let form = "application/x-www-form-urlencoded";
        let session = super::super::new_token();
        let csrf = super::super::new_token();
        let name = format!("trash_{}", &session[..16]);
        let user = sqlx::query(&crate::db::sql(
            "INSERT INTO users (username, email, password_hash, registered_at) VALUES (?, ?, 'unused', UTC_TIMESTAMP())",
        )).bind(&name).bind(format!("{name}@example.test")).execute(&pool).await.unwrap().last_insert_id();
        let mut fixtures = Vec::new();
        for index in 0..2 {
            let site = sqlx::query(&crate::db::sql(
                "INSERT INTO workspaces (owner_id, domain, site_title, timezone, site_language, created_at) VALUES (?, ?, 'Trash test', 'UTC', 'en', UTC_TIMESTAMP())",
            )).bind(user).bind(format!("{name}-{index}.test")).execute(&pool).await.unwrap().last_insert_id();
            let collection = sqlx::query(&crate::db::sql(
                "INSERT INTO content_types (workspace_id, name, slug, description, permalink_pattern, created_at) VALUES (?, 'Articles', 'articles', '', '/trash-test/{slug}', UTC_TIMESTAMP())",
            )).bind(site).execute(&pool).await.unwrap().last_insert_id();
            let entry = sqlx::query(&crate::db::sql(
                "INSERT INTO content_entries (content_type_id, title, slug, status, data, created_at, updated_at) VALUES (?, 'Recoverable post', 'recoverable-post', 'published', '{\"summary\":\"Keep this content\"}', UTC_TIMESTAMP(), UTC_TIMESTAMP())",
            )).bind(collection).execute(&pool).await.unwrap().last_insert_id();
            fixtures.push((site, collection, entry));
        }
        let (site, collection, entry) = fixtures[0];
        let (other_site, other_collection, other_entry) = fixtures[1];
        sqlx::query(&crate::db::sql(
            "UPDATE users SET current_workspace_id = ? WHERE id = ?",
        ))
        .bind(site)
        .bind(user)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(&crate::db::sql(
            "INSERT INTO sessions (token_hash, user_id, expires_at) VALUES (?, ?, TIMESTAMPADD(HOUR, 1, UTC_TIMESTAMP()))",
        )).bind(super::super::token_hash(&session)).bind(user).execute(&pool).await.unwrap();
        let cookies = format!("ord_session={session}; __Host-ord_csrf={csrf}");
        let hidden = format!("csrf={csrf}&workspace_id={site}");
        let base = format!("/ord-manage/content-types/{collection}/entries");
        let bulk = format!("{base}/status");
        let edit = format!("{base}/{entry}/edit");
        let delete = format!("{base}/{entry}/delete");
        let preview = format!("/sites/{site}/trash-test/recoverable-post");
        let snapshot: (String, String, String) = sqlx::query_as(&crate::db::sql(
            "SELECT title, CAST(data AS CHAR), slug FROM content_entries WHERE id = ?",
        ))
        .bind(entry)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            request(&app, "GET", &preview, "", "", form).await.0,
            StatusCode::OK
        );
        let (_, _, listing) = request(&app, "GET", &base, "", &cookies, form).await;
        assert!(listing.contains("Select all"));
        assert!(listing.contains("Move to Trash"));
        assert!(listing.contains("All entries (1)"));
        assert!(listing.contains(r#"id="entry-status""#));
        let (_, _, filtered) = request(
            &app,
            "GET",
            &format!("{base}?status=published"),
            "",
            &cookies,
            form,
        )
        .await;
        assert!(filtered.contains("Recoverable post"));
        assert!(filtered.contains("1 entry found"));
        let (_, _, filtered) = request(
            &app,
            "GET",
            &format!("{base}?status=draft"),
            "",
            &cookies,
            form,
        )
        .await;
        assert!(!filtered.contains("Recoverable post"));
        assert!(filtered.contains("0 entries found"));
        assert!(filtered.contains("No entries match this filter"));
        let (_, _, filtered) = request(
            &app,
            "GET",
            &format!("{base}?status=trash"),
            "",
            &cookies,
            form,
        )
        .await;
        assert!(filtered.contains("Recoverable post"));
        assert!(!filtered.contains("entries found"));
        assert_eq!(
            request(
                &app,
                "POST",
                &delete,
                &format!("workspace_id={site}&confirm=delete"),
                &cookies,
                form
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &delete,
                &format!("{hidden}&confirm=delete"),
                &cookies,
                form
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        let (_, _, listing) = request(&app, "GET", &base, "", &cookies, form).await;
        assert!(!listing.contains("Recoverable post"));
        assert!(listing.contains("All entries (0)"));
        assert!(listing.contains("Trash (1)"));
        let trash_path = format!("{base}?view=trash");
        let (_, _, trash) = request(&app, "GET", &trash_path, "", &cookies, form).await;
        assert!(trash.contains("Recoverable post"));
        assert!(trash.contains("Restore selected"));
        assert!(trash.contains(&format!("form=\"restore-entry-{entry}\"")));
        assert!(!trash.contains(&format!("href=\"{edit}\"")));
        // The status filter only applies to active entries.
        assert!(!trash.contains(r#"id="entry-status""#));
        let retained: (String, String, String) = sqlx::query_as(&crate::db::sql(
            "SELECT title, CAST(data AS CHAR), slug FROM content_entries WHERE id = ? AND status = 'trash'",
        )).bind(entry).fetch_one(&pool).await.unwrap();
        assert_eq!(retained, snapshot);
        assert_eq!(
            request(&app, "GET", &preview, "", "", form).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(&app, "GET", &edit, "", &cookies, form).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &edit,
                &format!("{hidden}&title=Changed&status=published"),
                &cookies,
                form
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        for action in ["published", "draft", "trash"] {
            assert_eq!(
                request(
                    &app,
                    "POST",
                    &bulk,
                    &format!("{hidden}&status={action}&entry_{entry}=1"),
                    &cookies,
                    form
                )
                .await
                .0,
                StatusCode::NOT_FOUND
            );
        }
        let restore = format!("{hidden}&status=restore&entry_{entry}=1");
        for (body, expected) in [
            (
                format!("workspace_id={site}&status=restore&entry_{entry}=1"),
                StatusCode::FORBIDDEN,
            ),
            (
                format!("csrf={csrf}&workspace_id={other_site}&status=restore&entry_{entry}=1"),
                StatusCode::CONFLICT,
            ),
            (
                format!("{restore}&entry_{other_entry}=1"),
                StatusCode::NOT_FOUND,
            ),
        ] {
            assert_eq!(
                request(&app, "POST", &bulk, &body, &cookies, form).await.0,
                expected
            );
        }
        assert_eq!(
            request(
                &app,
                "POST",
                &format!("/ord-manage/content-types/{other_collection}/entries/status"),
                &restore,
                &cookies,
                form
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(&app, "POST", &bulk, &restore, "", form).await.0,
            StatusCode::SEE_OTHER
        );
        let (status, headers, _) = request(&app, "POST", &bulk, &restore, &cookies, form).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            headers[header::LOCATION],
            format!("{base}?view=trash&restored=1")
        );
        let restored: (String, String, String) = sqlx::query_as(&crate::db::sql(
            "SELECT title, CAST(data AS CHAR), slug FROM content_entries WHERE id = ? AND status = 'draft'",
        )).bind(entry).fetch_one(&pool).await.unwrap();
        assert_eq!(restored, snapshot);
        assert_eq!(
            request(&app, "GET", &edit, "", &cookies, form).await.0,
            StatusCode::OK
        );
        assert_eq!(
            request(&app, "GET", &preview, "", "", form).await.0,
            StatusCode::NOT_FOUND
        );
        let (_, _, trash) = request(&app, "GET", &trash_path, "", &cookies, form).await;
        assert!(trash.contains("Trash is empty"));
        assert!(!trash.contains("Recoverable post"));

        // A selection larger than the former 200-entry cap must be handled in full.
        let mut selection = String::new();
        for index in 0..205 {
            let selected = sqlx::query(&crate::db::sql(
                "INSERT INTO content_entries (content_type_id, title, status, data, slug, created_at, updated_at) VALUES (?, 'Bulk trash test', 'draft', '{}', ?, UTC_TIMESTAMP(), UTC_TIMESTAMP())",
            )).bind(collection).bind(format!("bulk-trash-{index}")).execute(&pool).await.unwrap().last_insert_id();
            selection.push_str(&format!("&entry_{selected}=1"));
        }
        assert_eq!(
            request(
                &app,
                "POST",
                &bulk,
                &format!("{hidden}&status=trash{selection}&entry_{other_entry}=1"),
                &cookies,
                form
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        for (action, expected, feedback) in [
            ("trash", "trash", "trashed"),
            ("restore", "draft", "restored"),
        ] {
            let (status, headers, _) = request(
                &app,
                "POST",
                &bulk,
                &format!("{hidden}&status={action}{selection}"),
                &cookies,
                form,
            )
            .await;
            assert_eq!(status, StatusCode::SEE_OTHER);
            assert!(
                headers[header::LOCATION]
                    .to_str()
                    .unwrap()
                    .ends_with(&format!("{feedback}=205"))
            );
            let count: i64 = sqlx::query_scalar(&crate::db::sql(
                "SELECT COUNT(*) FROM content_entries WHERE content_type_id = ? AND title = 'Bulk trash test' AND status = ?",
            )).bind(collection).bind(expected).fetch_one(&pool).await.unwrap();
            assert_eq!(count, 205);
        }

        // Bulk purge asks for confirmation, then permanently deletes trashed rows only.
        let purge_path = format!("{base}/purge");
        let trash_selection = format!("{hidden}&status=trash{selection}");
        assert_eq!(
            request(&app, "POST", &bulk, &trash_selection, &cookies, form)
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        let purge = format!("{hidden}&status=purge{selection}");
        for (body, expected) in [
            (
                format!("workspace_id={site}&status=purge{selection}"),
                StatusCode::FORBIDDEN,
            ),
            (
                format!("{purge}&entry_{other_entry}=1"),
                StatusCode::NOT_FOUND,
            ),
            (
                format!("{hidden}&status=purge&entry_{entry}=1"),
                StatusCode::NOT_FOUND,
            ),
        ] {
            assert_eq!(
                request(&app, "POST", &bulk, &body, &cookies, form).await.0,
                expected
            );
        }
        let (status, _, confirm) = request(&app, "POST", &bulk, &purge, &cookies, form).await;
        assert_eq!(status, StatusCode::OK);
        assert!(confirm.contains("Delete 205 entries permanently?"));
        assert!(confirm.contains("cannot be undone"));
        assert!(confirm.contains("Bulk trash test"));
        assert!(confirm.contains(&format!("action=\"{purge_path}\"")));
        for (body, expected) in [
            (
                format!("{hidden}{selection}&entry_{other_entry}=1&confirm=delete"),
                StatusCode::NOT_FOUND,
            ),
            (format!("{hidden}{selection}"), StatusCode::BAD_REQUEST),
        ] {
            assert_eq!(
                request(&app, "POST", &purge_path, &body, &cookies, form)
                    .await
                    .0,
                expected
            );
        }
        let (status, headers, _) = request(
            &app,
            "POST",
            &purge_path,
            &format!("{hidden}{selection}&confirm=delete"),
            &cookies,
            form,
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            headers[header::LOCATION],
            format!("{base}?view=trash&purged=205")
        );
        let remaining: i64 = sqlx::query_scalar(&crate::db::sql(
            "SELECT COUNT(*) FROM content_entries WHERE content_type_id = ? AND title = 'Bulk trash test'",
        )).bind(collection).fetch_one(&pool).await.unwrap();
        assert_eq!(remaining, 0);
        let kept: i64 = sqlx::query_scalar(&crate::db::sql(
            "SELECT COUNT(*) FROM content_entries WHERE id = ? AND status = 'draft'",
        ))
        .bind(entry)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(kept, 1);
        let (_, _, trash) = request(&app, "GET", &trash_path, "", &cookies, form).await;
        assert!(trash.contains("Trash is empty"));
        sqlx::query(&crate::db::sql("DELETE FROM users WHERE id = ?"))
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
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
            request(&app, "GET", "/ord-manage/content-types", "", "", form)
                .await
                .0,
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
                    "/ord-manage/auth/register",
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
            let (status, headers, _) = request(
                &app,
                "POST",
                "/ord-manage/auth/login",
                &login,
                "",
                "application/json",
            )
            .await;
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
            let user_id: u64 =
                sqlx::query_scalar(&crate::db::sql("SELECT id FROM users WHERE username = ?"))
                    .bind(&name)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let site = sqlx::query(&crate::db::sql("INSERT INTO workspaces (owner_id, domain, site_title, timezone, site_language, created_at) VALUES (?, ?, 'Test site', 'UTC', 'en', UTC_TIMESTAMP())"))
                .bind(user_id).bind(format!("{}.example.com", name.replace('_', "-"))).execute(&pool).await.unwrap().last_insert_id();
            assert_eq!(
                request(
                    &app,
                    "GET",
                    &format!("/ord-manage/workspaces/{site}"),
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
            "/ord-manage/content-types/new",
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
                "/ord-manage/content-types/new",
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
        let (_, _, html) = request(&app, "GET", "/ord-manage/", "", cookies, form).await;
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
        let entry_id: u64 = sqlx::query_scalar(&crate::db::sql(
            "SELECT id FROM content_entries WHERE content_type_id = ?",
        ))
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
        let (_, _, html) = request(&app, "GET", "/ord-manage/", "", other_cookies, form).await;
        assert!(!html.contains("Articles"));
        let second_site = sqlx::query(&crate::db::sql("INSERT INTO workspaces (owner_id, domain, site_title, timezone, site_language, created_at) VALUES (?, ?, 'Second site', 'UTC', 'en', UTC_TIMESTAMP())"))
            .bind(user_id).bind(format!("second-{site}.example.com")).execute(&pool).await.unwrap().last_insert_id();
        assert_eq!(
            request(
                &app,
                "GET",
                &format!("/ord-manage/workspaces/{second_site}"),
                "",
                cookies,
                form
            )
            .await
            .0,
            StatusCode::OK
        );
        let (_, _, html) = request(&app, "GET", "/ord-manage/", "", cookies, form).await;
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
                "/ord-manage/content-types/new",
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
                "/ord-manage/content-types/new",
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
            &format!("/ord-manage/workspaces/{site}"),
            "",
            cookies,
            form,
        )
        .await;
        let (status, _, html) = request(&app, "GET", &edit_path, "", cookies, form).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("Updated entry"));
        assert!(!html.contains(">Products</span>"));
        let initial_slug: String = sqlx::query_scalar(&crate::db::sql(
            "SELECT slug FROM content_entries WHERE id = ?",
        ))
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
            "/ord-manage/login/{slug}",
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
        let domain: String = sqlx::query_scalar(&crate::db::sql(
            "SELECT domain FROM workspaces WHERE id = ?",
        ))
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
        sqlx::query(&crate::db::sql(
            "UPDATE workspaces SET timezone = 'Europe/Amsterdam' WHERE id = ?",
        ))
        .bind(site)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(&crate::db::sql("UPDATE content_entries SET created_at = '2026-01-10 23:30:00', updated_at = '2026-07-10 23:30:00' WHERE id = ?"))
            .bind(entry_id).execute(&pool).await.unwrap();
        let (_, _, editor) = request(&app, "GET", &edit_path, "", cookies, form).await;
        assert!(editor.contains("2026-01-11 00:30 CET"));
        assert!(editor.contains("2026-07-11 01:30 CEST"));
        assert!(editor.contains(&format!("href=\"{custom_preview}\"")));
        assert!(!editor.contains("Open on workspace domain"));
        assert!(editor.contains("<dt>Created</dt>"));
        assert!(editor.contains("<dt>Last changed</dt>"));
        sqlx::query(&crate::db::sql(
            "UPDATE workspaces SET date_format = 'dmy_slash', time_format = '12h' WHERE id = ?",
        ))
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
        sqlx::query(&crate::db::sql(
            "UPDATE workspaces SET timezone = 'Asia/Kolkata' WHERE id = ?",
        ))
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
        let generated: Vec<String> = sqlx::query_scalar(&crate::db::sql("SELECT slug FROM content_entries WHERE content_type_id = ? AND title = 'Same title' ORDER BY id"))
            .bind(id).fetch_all(&pool).await.unwrap();
        assert_eq!(generated, ["same-title", "same-title-2"]);
        let conflict = format!("{hidden}&name=News&slug=news&permalink_pattern=/blog/{{slug}}");
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/content-types/new",
                &conflict,
                cookies,
                form
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        let (_, headers, _) = request(
            &app,
            "POST",
            "/ord-manage/content-types/new",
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
        let second_collection_id: u64 = sqlx::query_scalar(&crate::db::sql(
            "SELECT id FROM content_types WHERE workspace_id = ? AND slug = 'articles'",
        ))
        .bind(second_site)
        .fetch_one(&pool)
        .await
        .unwrap();
        request(
            &app,
            "GET",
            &format!("/ord-manage/workspaces/{second_site}"),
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
                &format!("/ord-manage/content-types/{second_collection_id}/permalink"),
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
                &format!("/ord-manage/content-types/{second_collection_id}/entries/new"),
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
        sqlx::query(&crate::db::sql(
            "UPDATE workspaces SET domain = ? WHERE id = ?",
        ))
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
            &format!("/ord-manage/workspaces/{site}"),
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
        let legacy_id = sqlx::query(&crate::db::sql("INSERT INTO content_entries (content_type_id, title, status, data, created_at, updated_at) VALUES (?, 'Legacy private', 'published', '{}', UTC_TIMESTAMP(), UTC_TIMESTAMP())"))
            .bind(news_id).execute(&pool).await.unwrap().last_insert_id();
        super::super::permalinks::initialize(&pool).await.unwrap();
        let legacy_slug: String = sqlx::query_scalar(&crate::db::sql(
            "SELECT slug FROM content_entries WHERE id = ?",
        ))
        .bind(legacy_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(legacy_slug, format!("entry-{legacy_id}"));
        let pattern: Option<String> = sqlx::query_scalar(&crate::db::sql(
            "SELECT permalink_pattern FROM content_types WHERE id = ?",
        ))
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
        assert!(confirm.contains("Move entry to Trash?"));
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
            &format!("/ord-manage/workspaces/{second_site}"),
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
            &format!("/ord-manage/workspaces/{site}"),
            "",
            cookies,
            form,
        )
        .await;
        let remaining: i64 = sqlx::query_scalar(&crate::db::sql(
            "SELECT COUNT(*) FROM content_entries WHERE id = ?",
        ))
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
        assert!(listing.contains("aria-label=\"Move entry to Trash: Public post\""));
        let (status, headers, _) =
            request(&app, "POST", &delete_path, &confirmation, cookies, form).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            headers[header::LOCATION],
            format!("{collection_path}/entries?trashed=1")
        );
        let (_, _, listing) = request(
            &app,
            "GET",
            &format!("{collection_path}/entries?trashed=1"),
            "",
            cookies,
            form,
        )
        .await;
        assert!(listing.contains("1 entry moved to Trash."));
        assert!(!listing.contains("Public post"));
        assert_eq!(
            request(&app, "GET", &edit_path, "", cookies, form).await.0,
            StatusCode::NOT_FOUND
        );
        let (status, _, confirm) = request(&app, "GET", &delete_path, "", cookies, form).await;
        assert_eq!(status, StatusCode::OK);
        assert!(confirm.contains("Delete entry permanently?"));
        assert!(confirm.contains("cannot be undone"));
        assert!(confirm.contains("Public post"));
        let (_, _, trash) = request(
            &app,
            "GET",
            &format!("{collection_path}/entries?view=trash"),
            "",
            cookies,
            form,
        )
        .await;
        assert!(trash.contains(&format!("href=\"{delete_path}\"")));
        assert!(trash.contains("aria-label=\"Delete entry permanently: Public post\""));
        assert_eq!(
            request(
                &app,
                "POST",
                &delete_path,
                &format!("{hidden}&confirm=delete&unexpected=1"),
                cookies,
                form
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(&app, "POST", &delete_path, &hidden, cookies, form)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        let (status, headers, _) =
            request(&app, "POST", &delete_path, &confirmation, cookies, form).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            headers[header::LOCATION],
            format!("{collection_path}/entries?view=trash&purged=1")
        );
        let remaining: i64 = sqlx::query_scalar(&crate::db::sql(
            "SELECT COUNT(*) FROM content_entries WHERE id = ?",
        ))
        .bind(entry_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(remaining, 0);
        let (_, _, listing) = request(
            &app,
            "GET",
            &format!("{collection_path}/entries?view=trash&purged=1"),
            "",
            cookies,
            form,
        )
        .await;
        assert!(listing.contains("1 entry permanently deleted."));
        assert!(listing.contains("Trash is empty"));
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
            sqlx::query(&crate::db::sql("DELETE FROM users WHERE id = ?"))
                .bind(user)
                .execute(&pool)
                .await
                .unwrap();
        }
    }
}
