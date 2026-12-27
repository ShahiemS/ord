use super::themes::{Context, PageResult, Values, context, database, hidden, page, value, verify};
use super::{AppState, content, web};
use axum::{
    Form, Router,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use sqlx::{MySqlPool, Row};
use std::collections::HashSet;

const LOGO_KEY: &str = "logo";
const MAX_FIELDS: i64 = 32;

fn failure(status: StatusCode, message: &str) -> Response {
    (status, Html(web::document("Customizer", "workspace-page", &format!(
        r#"<main><section class="card w-full"><h1>Customizer</h1><p class="message error" role="alert">{}</p><p><a href="/ord-manage/customizer">Back to the customizer</a></p></section></main>"#, web::escape(message)
    )))).into_response()
}

pub(super) async fn initialize(pool: &MySqlPool) -> Result<(), sqlx::Error> {
    sqlx::query(&crate::db::sql(
        "CREATE TABLE IF NOT EXISTS site_fields (
            id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
            workspace_id BIGINT UNSIGNED NOT NULL,
            label VARCHAR(100) CHARACTER SET utf8mb4 NOT NULL,
            field_key VARCHAR(64) CHARACTER SET ascii NOT NULL,
            kind VARCHAR(16) CHARACTER SET ascii NOT NULL,
            field_value TEXT CHARACTER SET utf8mb4 NOT NULL,
            UNIQUE KEY workspace_field (workspace_id, field_key),
            FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
        ) ENGINE=InnoDB",
    ))
    .execute(pool)
    .await?;
    Ok(())
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/ord-manage/customizer", get(show).post(save))
        .route("/ord-manage/customizer/fields", post(add_field))
        .route(
            "/ord-manage/customizer/fields/{id}/edit",
            get(edit_field).post(update_field),
        )
        .route(
            "/ord-manage/customizer/fields/{id}/delete",
            get(confirm_delete_field).post(delete_field),
        )
        .layer(DefaultBodyLimit::max(262144))
}

struct SiteField {
    id: u64,
    label: String,
    key: String,
    kind: String,
    value: String,
}

async fn site_fields(pool: &MySqlPool, workspace_id: u64) -> Result<Vec<SiteField>, Response> {
    Ok(database(
        sqlx::query(&crate::db::sql("SELECT id, label, field_key, kind, field_value FROM site_fields WHERE workspace_id = ? ORDER BY id"))
            .bind(workspace_id)
            .fetch_all(pool)
            .await,
    )?
    .into_iter()
    .map(|row| SiteField {
        id: row.get("id"),
        label: row.get("label"),
        key: row.get("field_key"),
        kind: row.get("kind"),
        value: row.get("field_value"),
    })
    .collect())
}

pub(super) async fn site_values(pool: &MySqlPool, workspace_id: u64) -> (Values, HashSet<String>) {
    let mut values = Values::new();
    let mut html = HashSet::new();
    for row in sqlx::query(&crate::db::sql(
        "SELECT field_key, kind, field_value FROM site_fields WHERE workspace_id = ?",
    ))
    .bind(workspace_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default()
    {
        let key: String = row.get("field_key");
        if row.get::<&str, _>("kind") == "rich_text" {
            html.insert(key.clone());
        }
        values.insert(key, row.get("field_value"));
    }
    (values, html)
}

fn notice(query: &Values) -> &'static str {
    match value(query, "saved") {
        "1" => r#"<p class="message success" role="status">Customizer saved.</p>"#,
        _ => match value(query, "deleted") {
            "1" => r#"<p class="message success" role="status">Field deleted.</p>"#,
            _ => "",
        },
    }
}

async fn show(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let fields = site_fields(&state.pool, ctx.workspace_id).await?;
    let media = content::media_options(&state.pool, ctx.workspace_id).await;
    let hidden = hidden(&state, &headers, &ctx);
    let logo = fields
        .iter()
        .find(|field| field.key == LOGO_KEY)
        .map_or("", |field| field.value.as_str());
    let custom: Vec<&SiteField> = fields
        .iter()
        .filter(|field| field.key != LOGO_KEY)
        .collect();
    let logo_input =
        content::field_input("logo", "Default logo", "media", logo, false, &media, &[]);
    let notice = notice(&query);
    let mut rows = String::new();
    let mut inputs = String::new();
    for field in &custom {
        let label = web::escape(&field.label);
        let kind = content::KINDS
            .iter()
            .find(|(code, _)| *code == field.kind)
            .map_or("Unknown", |(_, label)| *label);
        rows.push_str(&format!(
            r#"<li class="collection-field"><div class="collection-field-name"><strong>{label}</strong><code>{{{{site:{}}}}}</code></div><span class="collection-field-kind">{kind}</span><div class="collection-field-actions"><a class="collection-field-action" href="/ord-manage/customizer/fields/{}/edit" aria-label="Field settings: {label}" title="Field settings"><svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6Z"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82-.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.01a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0-1.51 1h.01a1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1H3a2 2 0 1 1 0 4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.01a1.65 1.65 0 0 0 1.51 1Z"/></svg></a><a class="collection-icon-delete" href="/ord-manage/customizer/fields/{}/delete" aria-label="Delete field: {label}" title="Delete field"><svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="M3 6h18M9 6V3h6v3M5 6l1 15h12l1-15M10 10v7M14 10v7"/></svg></a></div></li>"#,
            web::escape(&field.key),
            field.id,
            field.id
        ));
        inputs.push_str(&content::field_input(
            &format!("f_{}", field.key),
            &field.label,
            &field.kind,
            &field.value,
            false,
            &media,
            &[],
        ));
    }
    let fields_card = if custom.is_empty() {
        r#"<section class="card collection-fields-card"><div class="collection-fields-heading"><div><h2>Custom fields <span class="collection-field-count">0 / 32</span></h2><p>Site-wide values your theme renders with <code>{{site:key}}</code>.</p></div></div><ul class="collection-field-list"><li class="collection-fields-empty"><span class="collection-empty-icon"><svg viewBox="0 0 24 24" width="24" height="24" aria-hidden="true"><rect x="4" y="4" width="16" height="16" rx="3"/><path d="M8 9h8M8 15h4"/></svg></span><h3>No custom fields yet</h3><p>Add a field for a tagline, a footer note, or anything every page should share.</p></li></ul></section>"#.to_owned()
    } else {
        format!(
            r#"<section class="card collection-fields-card"><div class="collection-fields-heading"><div><h2>Custom fields <span class="collection-field-count">{} / {MAX_FIELDS}</span></h2><p>Site-wide values your theme renders with <code>{{{{site:key}}}}</code>.</p></div></div><ul class="collection-field-list">{rows}</ul><form class="collection-fields-form" method="post" action="/ord-manage/customizer">{hidden}{inputs}<button class="primary" type="submit"><svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="m5 12 4 4L19 6"/></svg>Save fields</button></form></section>"#,
            custom.len()
        )
    };
    let builder = if custom.len() < MAX_FIELDS as usize {
        let options = content::KINDS
            .iter()
            .map(|(key, label)| format!(r#"<option value="{key}">{label}</option>"#))
            .collect::<String>();
        format!(
            r#"<section class="card collection-settings-panel" aria-labelledby="add-site-field-heading">
<div class="collection-panel-heading"><span class="collection-panel-icon"><svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><rect x="3" y="3" width="18" height="18" rx="3"/><path d="M12 8v8M8 12h8"/></svg></span><div><h2 id="add-site-field-heading">Add field</h2><p>Reusable in every template.</p></div></div>
<form method="post" action="/ord-manage/customizer/fields" data-field-builder>{hidden}
<div class="collection-form-field"><label for="site-field-label">Field label</label><input id="site-field-label" name="label" maxlength="100" placeholder="e.g. Footer note" required></div>
<div class="collection-form-field"><label for="site-field-key">Field key</label><input class="collection-code-input" id="site-field-key" name="key" maxlength="64" pattern="[a-z][a-z0-9_]*" placeholder="Generated from label" aria-describedby="site-field-key-hint"><p class="field-hint" id="site-field-key-hint">Generated automatically from the label. You can edit it if needed.</p></div>
<div class="collection-form-field"><label for="site-field-kind">Field type</label><select class="site-select" id="site-field-kind" name="kind">{options}</select></div>
<button class="primary" type="submit"><svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>Add field</button></form></section>"#
        )
    } else {
        format!(
            r#"<section class="card collection-settings-panel" aria-labelledby="add-site-field-heading"><div class="collection-panel-heading"><span class="collection-panel-icon"><svg viewBox="0 0 24 24" width="20" height="20" aria-hidden="true"><rect x="5" y="10" width="14" height="11" rx="2"/><path d="M8 10V7a4 4 0 0 1 8 0v3"/></svg></span><div><h2 id="add-site-field-heading">Field limit reached</h2><p>Your site stays consistent.</p></div></div><p class="collection-panel-note">You have reached the limit of {MAX_FIELDS} custom fields.</p></section>"#
        )
    };
    let body = format!(
        r#"<section class="dashboard menu-overview">
<div class="menu-overview-heading"><div><p class="eyebrow">DESIGN</p><h1>Customizer</h1><p class="menu-overview-description">Site-wide values the active theme renders with <code>{{{{site:key}}}}</code>, such as <code>{{{{site:logo}}}}</code>.</p></div><div class="menu-overview-actions"><a class="collection-secondary-action" href="/ord-manage/themes">Themes</a></div></div>{notice}
<div class="menu-overview-layout"><div class="menu-editor-main"><section class="card"><h2>Site identity</h2><p class="field-hint mt-4">The default logo for your templates, e.g. <code>&lt;img src="{{{{site:logo}}}}" alt="{{{{site_title}}}}"&gt;</code>.</p><form method="post" action="/ord-manage/customizer">{hidden}{logo_input}<button class="site-action mt-4" type="submit">Save logo</button></form></section>{fields_card}</div>
<aside class="collection-settings-sidebar" aria-label="Custom field settings">{builder}</aside></div></section>{picker}<script src="/assets/content.js" defer></script>"#,
        picker = content::media_picker_dialog()
    );
    Ok(page(&state, &headers, &ctx, "Customizer", &body, StatusCode::OK).await)
}

async fn save(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let fields = site_fields(&state.pool, ctx.workspace_id).await?;
    if let Some(logo) = values.get("logo") {
        if !content::valid_field_value("media", logo.trim(), &[]) {
            return Err(failure(
                StatusCode::BAD_REQUEST,
                "Choose a file from your media library for the default logo.",
            ));
        }
        database(
            sqlx::query(&crate::db::sql("INSERT INTO site_fields (workspace_id, label, field_key, kind, field_value) VALUES (?, 'Default logo', 'logo', 'media', ?) ON DUPLICATE KEY UPDATE field_value = VALUES(field_value)"))
                .bind(ctx.workspace_id)
                .bind(logo.trim())
                .execute(&state.pool)
                .await,
        )?;
    }
    for field in fields.iter().filter(|field| field.key != LOGO_KEY) {
        let input_name = format!("f_{}", field.key);
        let input = match values.get(&input_name).map(String::as_str) {
            Some(input) => input,
            None if field.kind == "boolean" => "",
            None => continue,
        };
        let input = if matches!(field.kind.as_str(), "long_text" | "rich_text") {
            input
        } else {
            input.trim()
        };
        if !content::valid_field_value(&field.kind, input, &[]) {
            return Err(failure(
                StatusCode::BAD_REQUEST,
                &format!(
                    "{} has an invalid value or exceeds its length limit.",
                    field.label
                ),
            ));
        }
        database(
            sqlx::query(&crate::db::sql(
                "UPDATE site_fields SET field_value = ? WHERE id = ? AND workspace_id = ?",
            ))
            .bind(content::field_stored_value(&field.kind, input, &[]))
            .bind(field.id)
            .bind(ctx.workspace_id)
            .execute(&state.pool)
            .await,
        )?;
    }
    Ok(web::redirect(&headers, "/ord-manage/customizer?saved=1"))
}

async fn add_field(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let label = value(&values, "label").trim();
    let generated = content::automatic_field_key(label);
    let key = match value(&values, "key").trim() {
        "" => generated.as_str(),
        key => key,
    };
    let kind = value(&values, "kind");
    if !content::valid_label(label, 100)
        || !content::valid_key(key, b'_')
        || key == LOGO_KEY
        || !content::KINDS.iter().any(|(code, _)| *code == kind)
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Provide a valid field label, key, and supported field type. The key logo is reserved.",
        ));
    }
    let count: i64 = database(
        sqlx::query_scalar(&crate::db::sql(
            "SELECT COUNT(*) FROM site_fields WHERE workspace_id = ? AND field_key != 'logo'",
        ))
        .bind(ctx.workspace_id)
        .fetch_one(&state.pool)
        .await,
    )?;
    if count >= MAX_FIELDS {
        return Err(failure(
            StatusCode::CONFLICT,
            "You have reached the limit of 32 custom fields.",
        ));
    }
    let result = sqlx::query(&crate::db::sql("INSERT INTO site_fields (workspace_id, label, field_key, kind, field_value) VALUES (?, ?, ?, ?, '')"))
        .bind(ctx.workspace_id)
        .bind(label)
        .bind(key)
        .bind(kind)
        .execute(&state.pool)
        .await;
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
    Ok(web::redirect(&headers, "/ord-manage/customizer"))
}

async fn edit_field(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let field = load_field(&state, &ctx, id).await?;
    if field.key == LOGO_KEY {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "The default logo cannot be edited.",
        ));
    }
    let label = web::escape(&field.label);
    let hidden = hidden(&state, &headers, &ctx);
    let options = content::KINDS
        .iter()
        .map(|(code, name)| {
            let selected = if *code == field.kind { " selected" } else { "" };
            format!(r#"<option value="{code}"{selected}>{name}</option>"#)
        })
        .collect::<String>();
    let body = format!(
        r#"<section class="collection-settings"><header class="collection-settings-heading"><div><p class="eyebrow">FIELD SETTINGS</p><h1>{label}</h1><p class="content-description">Site field / <code>{{{{site:{}}}}}</code></p></div><div class="collection-heading-actions"><a class="collection-secondary-action" href="/ord-manage/customizer">Back to customizer</a><a class="collection-secondary-action collection-danger" href="/ord-manage/customizer/fields/{id}/delete">Delete field</a></div></header>
<section class="card collection-settings-panel" aria-labelledby="site-field-settings-heading"><div class="collection-panel-heading"><div><h2 id="site-field-settings-heading">Field settings</h2></div></div>
<form method="post" action="/ord-manage/customizer/fields/{id}/edit">{hidden}
<div class="collection-form-field"><label for="site-field-label">Field label</label><input id="site-field-label" name="label" maxlength="100" value="{label}" required></div>
<div class="collection-form-field"><label for="site-field-kind">Field type</label><select class="site-select" id="site-field-kind" name="kind">{options}</select><p class="field-hint">Changing the type clears the saved value.</p></div>
<button class="primary" type="submit"><svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="m5 12 4 4L19 6"/></svg>Save field</button></form></section></section>"#,
        web::escape(&field.key)
    );
    Ok(page(
        &state,
        &headers,
        &ctx,
        "Field settings",
        &body,
        StatusCode::OK,
    )
    .await)
}

async fn update_field(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let field = load_field(&state, &ctx, id).await?;
    if field.key == LOGO_KEY {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "The default logo cannot be edited.",
        ));
    }
    let label = value(&values, "label").trim();
    let kind = value(&values, "kind");
    if !content::valid_label(label, 100)
        || !content::KINDS.iter().any(|(code, _)| *code == kind)
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Provide a valid field label and type.",
        ));
    }
    let stored = if kind == field.kind {
        field.value
    } else {
        String::new()
    };
    database(
        sqlx::query(&crate::db::sql(
            "UPDATE site_fields SET label = ?, kind = ?, field_value = ? WHERE id = ? AND workspace_id = ?",
        ))
        .bind(label)
        .bind(kind)
        .bind(stored)
        .bind(field.id)
        .bind(ctx.workspace_id)
        .execute(&state.pool)
        .await,
    )?;
    Ok(web::redirect(&headers, "/ord-manage/customizer?saved=1"))
}

async fn load_field(state: &AppState, ctx: &Context, id: u64) -> Result<SiteField, Response> {
    database(
        sqlx::query(&crate::db::sql("SELECT id, label, field_key, kind, field_value FROM site_fields WHERE id = ? AND workspace_id = ?"))
            .bind(id)
            .bind(ctx.workspace_id)
            .fetch_optional(&state.pool)
            .await,
    )?
    .map(|row| SiteField {
        id: row.get("id"),
        label: row.get("label"),
        key: row.get("field_key"),
        kind: row.get("kind"),
        value: row.get("field_value"),
    })
    .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Field not found."))
}

async fn confirm_delete_field(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let field = load_field(&state, &ctx, id).await?;
    let name = web::escape(&field.label);
    let hidden = hidden(&state, &headers, &ctx);
    let body = format!(
        r#"<section class="card w-full"><p class="eyebrow">DELETE FIELD</p><h1>Delete “{name}”?</h1><p class="intro">Templates rendering <code>{{{{site:{}}}}}</code> will show nothing in its place. This cannot be undone.</p><form method="post" action="/ord-manage/customizer/fields/{id}/delete">{hidden}<button class="primary entry-delete-confirm" type="submit">Delete field</button></form><p class="alternate"><a href="/ord-manage/customizer">Cancel</a></p></section>"#,
        web::escape(&field.key)
    );
    Ok(page(
        &state,
        &headers,
        &ctx,
        "Delete field",
        &body,
        StatusCode::OK,
    )
    .await)
}

async fn delete_field(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let field = load_field(&state, &ctx, id).await?;
    if field.key == LOGO_KEY {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "The default logo cannot be deleted. Clear its value in the Customizer instead.",
        ));
    }
    database(
        sqlx::query(&crate::db::sql(
            "DELETE FROM site_fields WHERE id = ? AND workspace_id = ?",
        ))
        .bind(id)
        .bind(ctx.workspace_id)
        .execute(&state.pool)
        .await,
    )?;
    Ok(web::redirect(&headers, "/ord-manage/customizer?deleted=1"))
}
