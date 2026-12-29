use super::themes::{Context, context, database, failure, hidden, value, verify};
use super::{AppState, permalinks, themes, web};
use axum::{
    Form, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use sqlx::{MySqlPool, Row};
use std::collections::HashMap;

type Values = HashMap<String, String>;
type PageResult = Result<Response, Response>;

const MAX_ITEMS: usize = 40;
const TARGETS: &[&str] = &["_self", "_blank", "_parent", "_top"];

#[derive(Serialize, Deserialize)]
struct Item {
    label: String,
    href: String,
    target: String,
    #[serde(default)]
    children: Vec<Item>,
}

pub(super) async fn initialize(pool: &MySqlPool) -> Result<(), sqlx::Error> {
    sqlx::query(&crate::db::sql(
        "CREATE TABLE IF NOT EXISTS menus (
        id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
        workspace_id BIGINT UNSIGNED NOT NULL,
        name VARCHAR(80) CHARACTER SET utf8mb4 NOT NULL,
        slug VARCHAR(60) CHARACTER SET ascii NOT NULL,
        items MEDIUMTEXT CHARACTER SET utf8mb4 NOT NULL,
        created_at DATETIME NOT NULL,
        updated_at DATETIME NOT NULL,
        UNIQUE KEY workspace_menu_slug (workspace_id, slug),
        FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
    ) ENGINE=InnoDB",
    ))
    .execute(pool)
    .await?;
    Ok(())
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/ord-manage/menus", get(list))
        .route("/ord-manage/menus/new", get(new_menu).post(create))
        .route("/ord-manage/menus/{id}", get(edit_page))
        .route("/ord-manage/menus/{id}/edit", get(edit_page).post(update))
        .route(
            "/ord-manage/menus/{id}/delete",
            get(confirm_delete).post(delete),
        )
        .layer(DefaultBodyLimit::max(262144))
}

async fn entry_links(pool: &MySqlPool, workspace_id: u64) -> HashMap<u64, String> {
    sqlx::query(&crate::db::sql("SELECT e.id, e.slug, t.permalink_pattern, t.permalink_slash FROM content_entries e JOIN content_types t ON t.id = e.content_type_id WHERE t.workspace_id = ? AND e.status = 'published' AND e.hidden = 0"))
        .bind(workspace_id)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter_map(|row| {
            let pattern = row.get::<Option<String>, _>("permalink_pattern")?;
            let slug = row.get::<Option<String>, _>("slug")?;
            Some((
                row.get("id"),
                permalinks::entry_url(&pattern, &slug, row.get::<i32, _>("permalink_slash") != 0)?,
            ))
        })
        .collect()
}

fn item_url(href: &str, links: &HashMap<u64, String>) -> Option<String> {
    if let Some(id) = href.strip_prefix("entry:") {
        return id
            .parse::<u64>()
            .ok()
            .and_then(|id| links.get(&id).cloned());
    }
    (href.starts_with('/')
        || href.starts_with("https://")
        || href.starts_with("http://")
        || href.starts_with("mailto:")
        || href.starts_with("tel:"))
    .then(|| href.to_owned())
}

fn menu_item_html(item: &Item, links: &HashMap<u64, String>) -> Option<String> {
    let url = item_url(&item.href, links)?;
    let target = if TARGETS.contains(&item.target.as_str()) && item.target != "_self" {
        format!(
            r#" target="{}"{}"#,
            item.target,
            if item.target == "_blank" {
                r#" rel="noopener noreferrer""#
            } else {
                ""
            }
        )
    } else {
        String::new()
    };
    let children = item
        .children
        .iter()
        .filter_map(|child| menu_item_html(child, links))
        .collect::<String>();
    let sublist = if children.is_empty() {
        String::new()
    } else {
        format!(r#"<ul class="menu-sublist">{children}</ul>"#)
    };
    Some(format!(
        r#"<li><a href="{}"{target}>{}</a>{sublist}</li>"#,
        web::escape(&url),
        web::escape(&item.label)
    ))
}

fn menu_html(name: &str, items: &[Item], links: &HashMap<u64, String>) -> String {
    let list = items
        .iter()
        .filter_map(|item| menu_item_html(item, links))
        .collect::<String>();
    format!(
        r#"<nav class="menu" aria-label="{}"><ul class="menu-list">{list}</ul></nav>"#,
        web::escape(name)
    )
}

pub(super) async fn rendered_menus(pool: &MySqlPool, workspace_id: u64) -> Values {
    let links = entry_links(pool, workspace_id).await;
    sqlx::query(&crate::db::sql(
        "SELECT slug, name, items FROM menus WHERE workspace_id = ?",
    ))
    .bind(workspace_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default()
    .into_iter()
    .filter_map(|row| {
        let items: Vec<Item> = serde_json::from_str(row.get::<&str, _>("items")).ok()?;
        Some((
            row.get::<String, _>("slug"),
            menu_html(row.get::<&str, _>("name"), &items, &links),
        ))
    })
    .collect()
}

async fn entry_options(pool: &MySqlPool, workspace_id: u64) -> Vec<(u64, String, String)> {
    sqlx::query(&crate::db::sql("SELECT e.id, e.title, t.name AS collection FROM content_entries e JOIN content_types t ON t.id = e.content_type_id WHERE t.workspace_id = ? AND e.status = 'published' ORDER BY t.name, e.title, e.id LIMIT 200"))
        .bind(workspace_id)
        .fetch_all(pool)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|row| {
            (
                row.get("id"),
                row.get::<String, _>("collection"),
                row.get::<String, _>("title"),
            )
        })
        .collect()
}

fn items_form(items: &[Item], entries: &[(u64, String, String)]) -> String {
    let entry_buttons = |selected: &str| {
        let mut html = String::new();
        let mut collection = "";
        for (id, group, title) in entries {
            if group != collection {
                collection = group;
                html.push_str(&format!(
                    r#"<span class="menu-link-group">{}</span>"#,
                    web::escape(group)
                ));
            }
            let value = format!("entry:{id}");
            html.push_str(&format!(
                r#"<button type="button" role="option" data-value="{value}" data-menu-collection="{}" data-menu-option-label="{}" aria-selected="{}">{}</button>"#,
                web::escape(group),
                web::escape(&format!("{group} — {title}")),
                if selected == value {
                    "true"
                } else {
                    "false"
                },
                web::escape(title)
            ));
        }
        html
    };
    let entry_label = |value: &str| {
        entries
            .iter()
            .find(|(id, ..)| format!("entry:{id}") == value)
            .map(|(_, group, title)| format!("{group} — {title}"))
    };
    let target_options = |selected: &str| {
        TARGETS
            .iter()
            .map(|target| {
                let label = match *target {
                    "_self" => "Same tab",
                    "_blank" => "New tab",
                    "_parent" => "Parent frame",
                    _ => "Top frame",
                };
                format!(
                    r#"<option value="{target}"{}>{label} ({target})</option>"#,
                    if selected == *target { " selected" } else { "" }
                )
            })
            .collect::<String>()
    };
    let blank = Item {
        label: String::new(),
        href: String::new(),
        target: "_self".into(),
        children: Vec::new(),
    };
    let item_form = |index: usize, item: &Item, depth: u8| {
        let (custom, href) = if item.href.starts_with("entry:") {
            ("", item.href.as_str())
        } else {
            (item.href.as_str(), "")
        };
        let url_hidden = if href.is_empty() { "" } else { " hidden" };
        let empty = if item.label.is_empty() {
            " data-empty"
        } else {
            ""
        };
        let current = web::escape(&entry_label(href).unwrap_or_else(|| "Custom link".into()));
        let title = if item.label.is_empty() {
            "New item"
        } else {
            &item.label
        };
        let source = if href.is_empty() {
            "Custom link"
        } else {
            "Collection entry"
        };
        let open = if item.label.is_empty() { " open" } else { "" };
        let href = web::escape(href);
        format!(
            r#"<details class="menu-item"{empty}{open} data-depth="{depth}"><summary class="menu-item-head"><button type="button" class="menu-item-handle" draggable="true" data-menu-drag aria-label="Drag to reorder, or use Alt and arrow keys" title="Drag to reorder"><svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="9" cy="6" r="1.6"/><circle cx="15" cy="6" r="1.6"/><circle cx="9" cy="12" r="1.6"/><circle cx="15" cy="12" r="1.6"/><circle cx="9" cy="18" r="1.6"/><circle cx="15" cy="18" r="1.6"/></svg></button><span class="menu-item-num">{:02}</span><strong data-menu-item-title>{}</strong><span class="menu-overview-source" data-menu-item-source>{source}</span><svg class="menu-item-chevron" viewBox="0 0 24 24" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg></summary><input type="hidden" name="item_depth_{index}" value="{depth}" data-menu-depth><div class="menu-item-body"><div class="menu-item-grid"><label class="menu-item-field"><span>Navigation label</span><input name="item_label_{index}" value="{}" maxlength="80" placeholder="e.g. Blog" data-menu-label></label><div class="menu-item-field menu-link-field"><span id="menu-link-label-{index}" data-menu-link-label>Link to</span><input type="hidden" name="item_link_{index}" value="{href}" data-menu-link><button type="button" class="site-select menu-link-toggle" data-menu-toggle aria-labelledby="menu-link-label-{index} menu-current-{index}" aria-haspopup="listbox" aria-expanded="false"><span id="menu-current-{index}" data-menu-current>{current}</span><svg viewBox="0 0 24 24" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg></button><div class="menu-link-panel" hidden><input type="search" class="menu-link-search" placeholder="Search collections or entries..." data-menu-search aria-label="Search collections or entries"><div class="menu-link-options" role="listbox" aria-label="Link destination"><button type="button" role="option" data-value="" aria-selected="{}">Custom link</button>{}</div><p class="menu-link-no-results" data-menu-no-results hidden>No matching entries. Try another search.</p></div></div><label class="menu-item-field" data-menu-url{url_hidden}><span>Custom URL</span><input name="item_url_{index}" value="{}" maxlength="2048" placeholder="https://example.com or /about"></label><label class="menu-item-field"><span>Opens in</span><select class="site-select" name="item_target_{index}">{}</select></label></div><div class="menu-item-tools"><div><button type="button" class="menu-item-move" data-menu-move="up" hidden>Move up</button><button type="button" class="menu-item-move" data-menu-move="down" hidden>Move down</button><button type="button" class="menu-item-indent" data-menu-indent hidden>Nest under previous</button><button type="button" class="menu-item-outdent" data-menu-outdent hidden>Move up a level</button></div><button type="button" class="menu-item-remove" data-menu-remove hidden>Remove item</button></div></div></details>"#,
            index + 1,
            web::escape(title),
            web::escape(&item.label),
            if href.is_empty() { "true" } else { "false" },
            entry_buttons(&href),
            web::escape(custom),
            target_options(&item.target)
        )
    };
    let mut rows = String::new();
    let mut index = 0;
    for item in items {
        rows.push_str(&item_form(index, item, 0));
        index += 1;
        for child in &item.children {
            rows.push_str(&item_form(index, child, 1));
            index += 1;
            for grandchild in &child.children {
                rows.push_str(&item_form(index, grandchild, 2));
                index += 1;
            }
        }
    }
    if index < MAX_ITEMS {
        rows.push_str(&item_form(index, &blank, 0));
    }
    rows.push_str(&format!(
        r#"<template data-menu-item-template>{}</template>"#,
        item_form(0, &blank, 0)
    ));
    rows
}

fn theme_panel(slug: &str) -> String {
    let slug = web::escape(if slug.is_empty() { "your-slug" } else { slug });
    format!(
        r#"<aside class="card menu-overview-theme" aria-labelledby="menu-theme-heading"><span class="menu-overview-theme-icon" aria-hidden="true"><svg viewBox="0 0 24 24"><path d="m8 6-6 6 6 6m8-12 6 6-6 6M14 4l-4 16"/></svg></span><h2 id="menu-theme-heading">Use in your theme</h2><p>Place this token in a theme file to display your menu.</p><code class="menu-overview-token" data-menu-token>{{{{menu:{slug}}}}}</code><p class="menu-overview-theme-hint">Works in <code>header.html</code>, <code>footer.html</code>, or any page template.</p><div class="menu-overview-theme-note"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="m5 12 4 4L19 6"/></svg><p>Changes appear on your site after you save the menu.</p></div></aside>"#
    )
}

fn menu_form(
    values: &Values,
    hidden: &str,
    menu_id: Option<u64>,
    error: Option<&str>,
    entries: &[(u64, String, String)],
) -> String {
    let name = web::escape(value(values, "name"));
    let slug = web::escape(value(values, "slug"));
    let error = error
        .map(|error| {
            format!(
                r#"<p class="message error" role="alert">{}</p>"#,
                web::escape(error)
            )
        })
        .unwrap_or_default();
    let (heading, action, submit, slug_auto, delete) = if let Some(id) = menu_id {
        (
            if name.is_empty() {
                "Edit menu".into()
            } else {
                name.clone()
            },
            format!("/ord-manage/menus/{id}/edit"),
            "Save menu",
            "",
            format!(
                r#"<a class="menu-overview-delete" href="/ord-manage/menus/{id}/delete"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M3 6h18M9 6V4h6v2M5 6l1 14h12l1-14M10 10v6m4-6v6"/></svg>Delete menu</a>"#
            ),
        )
    } else {
        (
            "New menu".into(),
            "/ord-manage/menus/new".into(),
            "Create menu",
            " data-slug-auto",
            String::new(),
        )
    };
    let items = parse_items(values, entries);
    let count = items.len();
    let count_label = if count == 1 {
        "1 item".into()
    } else {
        format!("{count} items")
    };
    let rows = items_form(&items, entries);
    let theme = theme_panel(value(values, "slug"));
    format!(
        r#"<section class="dashboard menu-overview menu-editor">
<form method="post" action="{action}" data-menu-form>{hidden}<div class="menu-overview-heading"><div><p class="eyebrow">WEBSITE NAVIGATION</p><h1 data-menu-heading>{heading}</h1><p class="menu-overview-description">Build your navigation. Open an item to edit, or drag to reorder.</p></div><div class="menu-overview-actions">{delete}<button class="site-action menu-editor-save" type="submit"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="m5 12 4 4L19 6"/></svg>{submit}</button></div></div>{error}
<div class="menu-overview-layout"><div class="menu-editor-main"><section class="card menu-editor-settings" aria-labelledby="menu-settings-heading"><h2 id="menu-settings-heading">Menu settings</h2><div class="menu-settings-grid"><div><label for="menu-name">Menu name</label><input id="menu-name" name="name" value="{name}" maxlength="80" placeholder="Main navigation" required></div><div><label for="menu-slug">Slug</label><input id="menu-slug" name="slug" value="{slug}"{slug_auto} maxlength="60" pattern="[a-z][a-z0-9-]*" placeholder="main-navigation" required><p class="field-hint">The identifier used by your theme.</p></div></div></section>
<section class="card menu-overview-items menu-editor-items" aria-labelledby="menu-items-heading"><div class="menu-overview-section-heading"><div><h2 id="menu-items-heading">Menu items <span class="menu-overview-count" data-menu-count>{count_label}</span></h2><p>Choose a collection entry or add your own link.</p></div></div><div class="menu-items" data-max-items="{MAX_ITEMS}">{rows}</div><div class="menu-editor-add-row"><button type="button" class="secondary menu-add" data-menu-add hidden><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>Add item</button><p>Drag to reorder. “Nest under previous” makes an item a submenu child. Items without a label are not saved.</p></div></section></div>{theme}</div></form><script src="/assets/menus.js" defer></script></section>"#
    )
}

fn parse_items(values: &Values, entries: &[(u64, String, String)]) -> Vec<Item> {
    let valid_entry = |id: u64| entries.iter().any(|(entry_id, ..)| *entry_id == id);
    let mut items: Vec<Item> = Vec::new();
    let mut total = 0;
    for index in 0..(MAX_ITEMS + 24) {
        let label = value(values, &format!("item_label_{index}")).trim();
        let link = value(values, &format!("item_link_{index}"));
        let url = value(values, &format!("item_url_{index}")).trim();
        let target = value(values, &format!("item_target_{index}"));
        let depth = value(values, &format!("item_depth_{index}"))
            .parse::<u8>()
            .unwrap_or(0);
        if label.is_empty() {
            continue;
        }
        let href = if let Some(id) = link.strip_prefix("entry:").and_then(|id| id.parse().ok())
            && valid_entry(id)
        {
            format!("entry:{id}")
        } else {
            url.to_owned()
        };
        let item = Item {
            label: label.to_owned(),
            href,
            target: if TARGETS.contains(&target) {
                target.to_owned()
            } else {
                "_self".into()
            },
            children: Vec::new(),
        };
        if depth >= 2
            && let Some(parent) = items.last_mut()
            && let Some(child) = parent.children.last_mut()
        {
            child.children.push(item);
        } else if depth >= 1
            && let Some(parent) = items.last_mut()
        {
            parent.children.push(item);
        } else {
            items.push(item);
        }
        total += 1;
        if total == MAX_ITEMS {
            break;
        }
    }
    items
}

fn each_item<'a>(items: &'a [Item]) -> Box<dyn Iterator<Item = &'a Item> + 'a> {
    Box::new(
        items
            .iter()
            .flat_map(|item| std::iter::once(item).chain(each_item(&item.children))),
    )
}

fn validate<'a>(values: &'a Values, items: &[Item]) -> Result<&'a str, &'static str> {
    let name = value(values, "name").trim();
    if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
        return Err("Menu name must contain 1–80 characters without control characters.");
    }
    if !themes::valid_slug(value(values, "slug").trim()) {
        return Err(
            "Use a slug of 1–60 lowercase letters, numbers, or hyphens, starting with a letter.",
        );
    }
    if each_item(items).any(|item| {
        !item.href.starts_with("entry:")
            && !item.href.starts_with('/')
            && !item.href.starts_with("https://")
            && !item.href.starts_with("http://")
            && !item.href.starts_with("mailto:")
            && !item.href.starts_with("tel:")
    }) {
        return Err(
            "Custom links must start with /, https://, http://, mailto:, or tel: — or pick an entry.",
        );
    }
    Ok(name)
}

async fn menu_page(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &Context,
    crumb: &str,
    title: &str,
    body: &str,
    status: StatusCode,
) -> Response {
    let token = web::csrf_token(headers, state.secure_cookies);
    let content =
        web::workspace_content_for_collection(state, &ctx.user, &token, "Menus", crumb, body, None)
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

async fn list(State(state): State<AppState>, headers: HeaderMap) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let rows = database(sqlx::query(&crate::db::sql("SELECT id, name, slug, JSON_LENGTH(items) AS count FROM menus WHERE workspace_id = ? ORDER BY name, id"))
        .bind(ctx.workspace_id).fetch_all(&state.pool).await)?;
    let mut cards = String::new();
    for row in rows {
        let id: u64 = row.get("id");
        let name = web::escape(row.get::<&str, _>("name"));
        let slug = web::escape(row.get::<&str, _>("slug"));
        let count: i64 = row.get("count");
        cards.push_str(&format!(r#"<a class="card site-card" href="/ord-manage/menus/{id}"><span class="workspace-avatar">M</span><div class="min-w-0"><h2>{name}</h2><p>{{{{menu:{slug}}}}} · {count} items</p></div><span class="site-open">Open →</span></a>"#));
    }
    if cards.is_empty() {
        cards = "<section class=\"card\"><h2>No menus yet</h2><p>Create a menu, then render it in a theme with <code>{{menu:slug}}</code>.</p></section>".into();
    }
    let body = format!(
        r#"<section class="dashboard"><div class="dashboard-heading"><div><p class="eyebrow">NAVIGATION</p><h1>Menus</h1><p class="intro">Link lists for this site’s themes.</p></div><a class="site-action" href="/ord-manage/menus/new">+ New menu</a></div><div class="grid gap-4">{cards}</div></section>"#
    );
    Ok(menu_page(
        &state,
        &headers,
        &ctx,
        "Menus",
        "Menus",
        &body,
        StatusCode::OK,
    )
    .await)
}

async fn new_menu(State(state): State<AppState>, headers: HeaderMap) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let entries = entry_options(&state.pool, ctx.workspace_id).await;
    let body = menu_form(
        &Values::new(),
        &hidden(&state, &headers, &ctx),
        None,
        None,
        &entries,
    );
    Ok(menu_page(
        &state,
        &headers,
        &ctx,
        "New menu",
        "New menu",
        &body,
        StatusCode::OK,
    )
    .await)
}

async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let entries = entry_options(&state.pool, ctx.workspace_id).await;
    let items = parse_items(&values, &entries);
    let name = match validate(&values, &items) {
        Ok(name) => name,
        Err(message) => {
            let body = menu_form(
                &values,
                &hidden(&state, &headers, &ctx),
                None,
                Some(message),
                &entries,
            );
            return Ok(menu_page(
                &state,
                &headers,
                &ctx,
                "New menu",
                "New menu",
                &body,
                StatusCode::BAD_REQUEST,
            )
            .await);
        }
    };
    let json = serde_json::to_string(&items).map_err(|_| {
        failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save the menu.",
        )
    })?;
    let result = sqlx::query(&crate::db::sql("INSERT INTO menus (workspace_id, name, slug, items, created_at, updated_at) VALUES (?, ?, ?, ?, UTC_TIMESTAMP(), UTC_TIMESTAMP())"))
        .bind(ctx.workspace_id).bind(name).bind(value(&values, "slug").trim()).bind(json)
        .execute(&state.pool).await;
    match result {
        Ok(result) => Ok(web::redirect(
            &headers,
            &format!("/ord-manage/menus/{}", result.last_insert_id()),
        )),
        Err(error)
            if error
                .as_database_error()
                .is_some_and(|error| error.is_unique_violation()) =>
        {
            let body = menu_form(
                &values,
                &hidden(&state, &headers, &ctx),
                None,
                Some("A menu with that slug already exists in this workspace."),
                &entries,
            );
            Ok(menu_page(
                &state,
                &headers,
                &ctx,
                "New menu",
                "New menu",
                &body,
                StatusCode::CONFLICT,
            )
            .await)
        }
        Err(_) => Err(failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not create the menu. Please try again.",
        )),
    }
}

struct Loaded {
    name: String,
    slug: String,
    items: Vec<Item>,
}

async fn load_menu(pool: &MySqlPool, workspace_id: u64, id: u64) -> Result<Loaded, Response> {
    let row = database(
        sqlx::query(&crate::db::sql(
            "SELECT name, slug, items FROM menus WHERE id = ? AND workspace_id = ?",
        ))
        .bind(id)
        .bind(workspace_id)
        .fetch_optional(pool)
        .await,
    )?
    .ok_or_else(|| {
        failure(
            StatusCode::NOT_FOUND,
            "Menu not found in the active workspace.",
        )
    })?;
    let items = serde_json::from_str(row.get::<&str, _>("items")).unwrap_or_default();
    Ok(Loaded {
        name: row.get("name"),
        slug: row.get("slug"),
        items,
    })
}

async fn edit_page(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let menu = load_menu(&state.pool, ctx.workspace_id, id).await?;
    let crumb = format!("Menus / {}", menu.name);
    let entries = entry_options(&state.pool, ctx.workspace_id).await;
    let values = Values::from([("name".into(), menu.name), ("slug".into(), menu.slug)]);
    let mut body_values = values;
    let mut index = 0;
    for item in &menu.items {
        for (depth, node) in [(0, item)]
            .into_iter()
            .chain(item.children.iter().map(|child| (1, child)))
            .chain(
                item.children
                    .iter()
                    .flat_map(|child| child.children.iter().map(|grand| (2, grand))),
            )
        {
            body_values.insert(format!("item_label_{index}"), node.label.clone());
            if node.href.starts_with("entry:") {
                body_values.insert(format!("item_link_{index}"), node.href.clone());
            } else {
                body_values.insert(format!("item_url_{index}"), node.href.clone());
            }
            body_values.insert(format!("item_target_{index}"), node.target.clone());
            body_values.insert(format!("item_depth_{index}"), depth.to_string());
            index += 1;
        }
    }
    let body = menu_form(
        &body_values,
        &hidden(&state, &headers, &ctx),
        Some(id),
        None,
        &entries,
    );
    Ok(menu_page(
        &state,
        &headers,
        &ctx,
        &crumb,
        "Edit menu",
        &body,
        StatusCode::OK,
    )
    .await)
}

async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    load_menu(&state.pool, ctx.workspace_id, id).await?;
    let entries = entry_options(&state.pool, ctx.workspace_id).await;
    let items = parse_items(&values, &entries);
    let name = match validate(&values, &items) {
        Ok(name) => name,
        Err(message) => {
            let body = menu_form(
                &values,
                &hidden(&state, &headers, &ctx),
                Some(id),
                Some(message),
                &entries,
            );
            return Ok(menu_page(
                &state,
                &headers,
                &ctx,
                &format!("Menus / {}", value(&values, "name")),
                "Edit menu",
                &body,
                StatusCode::BAD_REQUEST,
            )
            .await);
        }
    };
    let json = serde_json::to_string(&items).map_err(|_| {
        failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save the menu.",
        )
    })?;
    let result = sqlx::query(&crate::db::sql("UPDATE menus SET name = ?, slug = ?, items = ?, updated_at = UTC_TIMESTAMP() WHERE id = ? AND workspace_id = ?"))
        .bind(name).bind(value(&values, "slug").trim()).bind(json)
        .bind(id).bind(ctx.workspace_id).execute(&state.pool).await;
    match result {
        Ok(result) if result.rows_affected() == 1 => {
            Ok(web::redirect(&headers, &format!("/ord-manage/menus/{id}")))
        }
        Ok(_) => Err(failure(StatusCode::NOT_FOUND, "Menu not found.")),
        Err(error)
            if error
                .as_database_error()
                .is_some_and(|error| error.is_unique_violation()) =>
        {
            let body = menu_form(
                &values,
                &hidden(&state, &headers, &ctx),
                Some(id),
                Some("A menu with that slug already exists in this workspace."),
                &entries,
            );
            Ok(menu_page(
                &state,
                &headers,
                &ctx,
                &format!("Menus / {}", value(&values, "name")),
                "Edit menu",
                &body,
                StatusCode::CONFLICT,
            )
            .await)
        }
        Err(_) => Err(failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save the menu. Please try again.",
        )),
    }
}

async fn confirm_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let menu = load_menu(&state.pool, ctx.workspace_id, id).await?;
    let name = web::escape(&menu.name);
    let hidden = hidden(&state, &headers, &ctx);
    let body = format!(
        r#"<section class="card w-full"><p class="eyebrow">DELETE MENU</p><h1>Delete “{name}”?</h1><p class="intro">Themes using this menu will render nothing in its place. This cannot be undone.</p><form method="post" action="/ord-manage/menus/{id}/delete">{hidden}<button class="primary entry-delete-confirm" type="submit">Delete menu</button></form><p class="alternate"><a href="/ord-manage/menus/{id}">Cancel</a></p></section>"#
    );
    Ok(menu_page(
        &state,
        &headers,
        &ctx,
        "Delete menu",
        "Delete menu",
        &body,
        StatusCode::OK,
    )
    .await)
}

async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    load_menu(&state.pool, ctx.workspace_id, id).await?;
    database(
        sqlx::query(&crate::db::sql(
            "DELETE FROM menus WHERE id = ? AND workspace_id = ?",
        ))
        .bind(id)
        .bind(ctx.workspace_id)
        .execute(&state.pool)
        .await,
    )?;
    Ok(web::redirect(&headers, "/ord-manage/menus"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_items_render_targets_and_resolve_entries() {
        let links = HashMap::from([(9, "/blog/first-post".to_owned())]);
        let items = vec![
            Item {
                label: "Blog".into(),
                href: "entry:9".into(),
                target: "_self".into(),
                children: vec![Item {
                    label: "First".into(),
                    href: "/blog/first-post".into(),
                    target: "_self".into(),
                    children: vec![],
                }],
            },
            Item {
                label: "External <b>".into(),
                href: "https://example.com".into(),
                target: "_blank".into(),
                children: vec![],
            },
            Item {
                label: "Gone".into(),
                href: "entry:999".into(),
                target: "_self".into(),
                children: vec![],
            },
            Item {
                label: "Bad".into(),
                href: "javascript:alert(1)".into(),
                target: "_blank".into(),
                children: vec![],
            },
        ];
        let html = menu_html("Main", &items, &links);
        assert!(html.contains(r#"href="/blog/first-post""#));
        assert!(html.contains(r#"<ul class="menu-sublist">"#));
        assert!(html.contains("First"));
        assert!(
            html.contains(
                r#"href="https://example.com" target="_blank" rel="noopener noreferrer""#
            )
        );
        assert!(html.contains("External &lt;b&gt;"));
        assert!(!html.contains("Gone"));
        assert!(!html.contains("javascript:"));
    }

    #[test]
    fn parses_item_rows() {
        let entries = vec![(3u64, "Blog".to_owned(), "Post".to_owned())];
        let values = Values::from([
            ("item_label_0".into(), "Home".into()),
            ("item_url_0".into(), "/".into()),
            ("item_target_0".into(), "_self".into()),
            ("item_label_1".into(), "Post".into()),
            ("item_link_1".into(), "entry:3".into()),
            ("item_target_1".into(), "_blank".into()),
            ("item_label_2".into(), "Unknown entry".into()),
            ("item_link_2".into(), "entry:77".into()),
            ("item_url_2".into(), "/fallback".into()),
            ("item_target_2".into(), "_blank".into()),
            ("item_label_3".into(), "".into()),
            ("item_label_4".into(), "Child".into()),
            ("item_link_4".into(), "entry:3".into()),
            ("item_depth_4".into(), "1".into()),
            ("item_target_4".into(), "_self".into()),
            ("item_label_5".into(), "Grandchild".into()),
            ("item_url_5".into(), "/deep".into()),
            ("item_depth_5".into(), "2".into()),
            ("item_target_5".into(), "_blank".into()),
        ]);
        let items = parse_items(&values, &entries);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].href, "/");
        assert_eq!(items[1].href, "entry:3");
        assert_eq!(items[1].target, "_blank");
        assert_eq!(items[2].href, "/fallback");
        assert_eq!(items[2].children.len(), 1);
        assert_eq!(items[2].children[0].label, "Child");
        assert_eq!(items[2].children[0].children.len(), 1);
        assert_eq!(items[2].children[0].children[0].label, "Grandchild");
        assert_eq!(items[2].children[0].children[0].target, "_blank");
    }
}
