use super::{
    AppState, User, content,
    web::{self},
    workspaces,
};
use axum::{
    Form, Router,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
type Values = std::collections::HashMap<String, String>;
use sqlx::{MySqlPool, Row};
use std::{collections::HashMap, path::PathBuf, sync::Arc};

const MAX_UPLOAD: usize = 8 * 1024 * 1024;
const MAX_FILE: u64 = 2 * 1024 * 1024;
const MAX_ZIP_FILES: usize = 200;
const MAX_ASSET: u64 = 2 * 1024 * 1024;

const HOOKS: &[&str] = &[
    "content.before_save",
    "content.after_save",
    "content.before_render",
    "theme.head",
    "theme.footer",
    "admin.navigation",
    "admin.dashboard",
];

pub(super) fn dir() -> PathBuf {
    PathBuf::from(std::env::var("ORD_PLUGINS_DIR").unwrap_or_else(|_| "plugins".into()))
}

#[derive(Deserialize)]
struct Manifest {
    plugin: PluginMeta,
    #[serde(default)]
    nav: Vec<NavItem>,
    #[serde(default)]
    settings: SettingsDecl,
    #[serde(default)]
    fields: Vec<FieldDecl>,
}

#[derive(Deserialize)]
struct PluginMeta {
    id: String,
    name: String,
    #[serde(default)]
    description: String,
    version: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    min_ord_version: String,
    #[serde(default = "default_entrypoint")]
    entrypoint: String,
    #[serde(default)]
    preview: String,
    #[serde(default)]
    editor_assets: Vec<String>,
}

fn default_entrypoint() -> String {
    "plugin.wasm".into()
}

#[derive(Deserialize)]
struct NavItem {
    label: String,
    url: String,
    #[serde(default)]
    children: Vec<NavItem>,
}

fn valid_nav(item: &NavItem) -> bool {
    !item.label.trim().is_empty() && item.url.starts_with("/ord-manage/") && item.url.len() <= 200
}

/// A plugin sidebar entry with optional child links.
pub(super) struct PluginNav {
    pub label: String,
    pub url: String,
    pub children: Vec<(String, String)>,
}

#[derive(Deserialize, Default)]
struct SettingsDecl {
    #[serde(default)]
    fields: Vec<FieldDecl>,
}

#[derive(Deserialize, Clone)]
struct FieldDecl {
    key: String,
    label: String,
    #[serde(default = "text_kind")]
    kind: String,
    #[serde(default)]
    hint: String,
    #[serde(default)]
    section: String,
}

fn text_kind() -> String {
    "text".into()
}

pub(super) struct Plugin {
    id: String,
    name: String,
    description: String,
    version: String,
    author: String,
    min_ord_version: String,
    compatible: bool,
    wasm: Option<Arc<crate::wasm::WasmPlugin>>,
    nav: Vec<NavItem>,
    settings_fields: Vec<FieldDecl>,
    content_fields: Vec<FieldDecl>,
    hooks: Vec<&'static str>,
    preview: String,
    editor_assets: Vec<String>,
}

fn valid_id(id: &str) -> bool {
    (2..=64).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn compatible(min: &str) -> bool {
    let (Ok(min), Ok(current)) = (
        semver::Version::parse(min.trim()),
        semver::Version::parse(env!("CARGO_PKG_VERSION")),
    ) else {
        return min.trim().is_empty();
    };
    current >= min
}

fn load_plugin(path: &std::path::Path) -> Option<Plugin> {
    let manifest = std::fs::read_to_string(path.join("plugin.toml")).ok()?;
    let manifest: Manifest = toml::from_str(&manifest).ok()?;
    if !valid_id(&manifest.plugin.id)
        || manifest.plugin.name.trim().is_empty()
        || manifest.plugin.name.chars().count() > 80
    {
        return None;
    }
    let valid_fields = |fields: &Vec<FieldDecl>| {
        fields.len() <= 32
            && fields.iter().all(|field| {
                (1..=60).contains(&field.key.len())
                    && field
                        .key
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                    && content::KINDS.iter().any(|(kind, _)| *kind == field.kind)
            })
    };
    let valid_assets = manifest.plugin.editor_assets.len() <= 8
        && manifest.plugin.editor_assets.iter().all(|file| {
            (1..=80).contains(&file.len())
                && !file.starts_with('.')
                && (file.ends_with(".css") || file.ends_with(".js"))
                && file
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        });
    if !valid_fields(&manifest.settings.fields) || !valid_fields(&manifest.fields) || !valid_assets
    {
        return None;
    }
    let wasm = crate::wasm::load(&path.join(&manifest.plugin.entrypoint));
    let hooks = wasm.as_ref().map_or(Vec::new(), |wasm| {
        HOOKS
            .iter()
            .copied()
            .filter(|hook| wasm.has_hook(hook))
            .collect()
    });
    let compatible = compatible(&manifest.plugin.min_ord_version);
    Some(Plugin {
        id: manifest.plugin.id,
        name: manifest.plugin.name.trim().into(),
        description: manifest.plugin.description,
        version: manifest.plugin.version,
        author: manifest.plugin.author,
        min_ord_version: manifest.plugin.min_ord_version,
        compatible,
        wasm,
        nav: manifest
            .nav
            .into_iter()
            .filter(valid_nav)
            .map(|mut item| {
                item.children.retain(valid_nav);
                item.children.truncate(8);
                item
            })
            .collect(),
        settings_fields: manifest.settings.fields,
        content_fields: manifest.fields,
        hooks,
        preview: manifest
            .plugin
            .preview
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|kind| matches!(*kind, "serp" | "social"))
            .collect::<Vec<_>>()
            .join(" "),
        editor_assets: manifest.plugin.editor_assets,
    })
}

/// All plugins found in the plugins directory, discovered fresh each call.
pub(super) fn discover() -> Vec<Plugin> {
    let Ok(entries) = std::fs::read_dir(dir()) else {
        return Vec::new();
    };
    let mut plugins: Vec<Plugin> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| load_plugin(&entry.path()))
        .collect();
    plugins.sort_by(|a, b| a.id.cmp(&b.id));
    plugins
}

pub(super) async fn initialize(pool: &MySqlPool) -> Result<(), sqlx::Error> {
    sqlx::query(&crate::db::sql(
        "CREATE TABLE IF NOT EXISTS workspace_plugins (
            id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
            workspace_id BIGINT UNSIGNED NOT NULL,
            plugin_id VARCHAR(64) CHARACTER SET ascii NOT NULL,
            active TINYINT(1) NOT NULL DEFAULT 0,
            settings JSON NULL,
            UNIQUE KEY workspace_plugin (workspace_id, plugin_id)
        ) ENGINE=InnoDB",
    ))
    .execute(pool)
    .await?;
    Ok(())
}

async fn states(
    pool: &MySqlPool,
    workspace_id: u64,
) -> Result<HashMap<String, (bool, serde_json::Value)>, sqlx::Error> {
    let rows = sqlx::query(&crate::db::sql(
        "SELECT plugin_id, active, CAST(settings AS CHAR) AS settings FROM workspace_plugins WHERE workspace_id = ?",
    ))
    .bind(workspace_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            (
                row.get::<String, _>("plugin_id"),
                (
                    row.get::<i8, _>("active") != 0,
                    row.get::<Option<&str>, _>("settings")
                        .and_then(|s| serde_json::from_str(s).ok())
                        .unwrap_or(serde_json::Value::Object(Default::default())),
                ),
            )
        })
        .collect())
}

/// Discovered plugins that are active for this workspace, with their settings.
async fn active(pool: &MySqlPool, workspace_id: u64) -> Vec<(Plugin, serde_json::Value)> {
    let Ok(states) = states(pool, workspace_id).await else {
        return Vec::new();
    };
    discover()
        .into_iter()
        .filter(|plugin| plugin.compatible && plugin.wasm.is_some())
        .filter_map(|plugin| {
            let (active, settings) = states.get(&plugin.id)?;
            active.then(|| (plugin, settings.clone()))
        })
        .collect()
}

fn invoke(
    plugin: &Plugin,
    settings: &serde_json::Value,
    hook: &str,
    data: &serde_json::Value,
) -> Option<serde_json::Value> {
    let wasm = plugin.wasm.as_ref()?;
    let input = serde_json::json!({
        "plugin": plugin.id,
        "settings": settings,
        "data": data,
    });
    let output = wasm.call(hook, &input.to_string())?;
    if output.is_empty() {
        return None;
    }
    serde_json::from_str(&output).ok()
}

/// Fold-style hook: each plugin may return a new `data` object.
pub(super) async fn transform(
    pool: &MySqlPool,
    workspace_id: u64,
    hook: &str,
    mut data: serde_json::Value,
) -> serde_json::Value {
    for (plugin, settings) in active(pool, workspace_id).await {
        if let Some(output) = invoke(&plugin, &settings, hook, &data)
            && output.is_object()
        {
            data = output;
        }
    }
    data
}

/// Append-style hook: concatenates `html` strings returned by plugins.
pub(super) async fn hook_html(
    pool: &MySqlPool,
    workspace_id: u64,
    hook: &str,
    data: &serde_json::Value,
) -> String {
    let mut html = String::new();
    for (plugin, settings) in active(pool, workspace_id).await {
        if let Some(output) = invoke(&plugin, &settings, hook, data) {
            if let Some(text) = output.as_str() {
                html.push_str(text);
            } else if let Some(text) = output.get("html").and_then(|v| v.as_str()) {
                html.push_str(text);
            }
        }
    }
    html
}

/// Values for `{{plugin:name}}` template tokens: every `fn_*` export.
pub(super) async fn template_vars(
    pool: &MySqlPool,
    workspace_id: u64,
    data: &serde_json::Value,
) -> Values {
    let mut vars = HashMap::new();
    for (plugin, settings) in active(pool, workspace_id).await {
        let Some(wasm) = plugin.wasm.as_ref() else {
            continue;
        };
        for name in wasm.function_names() {
            if let Some(output) = invoke_named(wasm, &plugin, &settings, &name, data) {
                vars.insert(name.trim_start_matches("fn_").to_owned(), output);
            }
        }
    }
    vars
}

fn invoke_named(
    wasm: &crate::wasm::WasmPlugin,
    plugin: &Plugin,
    settings: &serde_json::Value,
    export: &str,
    data: &serde_json::Value,
) -> Option<String> {
    let input = serde_json::json!({
        "plugin": plugin.id,
        "settings": settings,
        "data": data,
    });
    wasm.call_named(export, &input.to_string())
        .filter(|output| !output.is_empty())
}

/// Sidebar items: manifest `[[nav]]` entries plus `admin.navigation` hook results.
/// Items may carry `children` for nested sidebar links.
pub(super) async fn navigation_items(pool: &MySqlPool, workspace_id: u64) -> Vec<PluginNav> {
    let mut items: Vec<PluginNav> = Vec::new();
    let push = |items: &mut Vec<PluginNav>, label: String, url: String, children: Vec<(String, String)>| {
        if !items.iter().any(|existing| existing.url == url) {
            items.push(PluginNav { label, url, children });
        }
    };
    for (plugin, settings) in active(pool, workspace_id).await {
        for item in &plugin.nav {
            let children = item
                .children
                .iter()
                .map(|child| (child.label.clone(), child.url.clone()))
                .collect();
            push(&mut items, item.label.clone(), item.url.clone(), children);
        }
        if let Some(output) = invoke(
            &plugin,
            &settings,
            "admin.navigation",
            &serde_json::json!({}),
        ) {
            let list = output
                .as_array()
                .or_else(|| output.get("items").and_then(|v| v.as_array()));
            if let Some(list) = list {
                for item in list.iter().filter_map(|v| {
                    let label = v.get("label")?.as_str()?.to_owned();
                    let url = v.get("url")?.as_str()?.to_owned();
                    let children = v
                        .get("children")
                        .and_then(|c| c.as_array())
                        .map(|c| {
                            c.iter()
                                .filter_map(|child| {
                                    let label = child.get("label")?.as_str()?.to_owned();
                                    let url = child.get("url")?.as_str()?.to_owned();
                                    (label.len() <= 60
                                        && url.starts_with("/ord-manage/")
                                        && url.len() <= 200)
                                        .then_some((label, url))
                                })
                                .take(8)
                                .collect()
                        })
                        .unwrap_or_default();
                    (label.len() <= 60 && url.starts_with('/') && url.len() <= 200)
                        .then_some((label, url, children))
                }) {
                    push(&mut items, item.0, item.1, item.2);
                }
            }
        }
    }
    items
}

/// Dashboard widget HTML from `admin.dashboard` hooks.
pub(super) async fn dashboard_widgets(pool: &MySqlPool, workspace_id: u64) -> String {
    hook_html(
        pool,
        workspace_id,
        "admin.dashboard",
        &serde_json::json!({}),
    )
    .await
}

/// Plugin-declared custom entry fields, namespaced as `plugin_{id}_{key}`.
pub(super) async fn content_fields(pool: &MySqlPool, workspace_id: u64) -> Vec<content::Field> {
    let mut fields = Vec::new();
    for (plugin, _) in active(pool, workspace_id).await {
        for field in &plugin.content_fields {
            fields.push(content::Field {
                label: field.label.clone(),
                key: format!("plugin_{}_{}", plugin.id.replace('-', "_"), field.key),
                kind: field.kind.clone(),
                required: false,
                group: plugin.name.clone(),
                section: field.section.clone(),
                hint: field.hint.clone(),
                preview: plugin.preview.clone(),
                editor_assets: plugin
                    .editor_assets
                    .iter()
                    .map(|file| format!("/plugins/{}/assets/{file}", plugin.id))
                    .collect(),
            });
        }
    }
    fields
}

// ---------- admin pages ----------

type PageResult = Result<Response, Response>;

struct Context {
    user: User,
    workspace_id: u64,
    csrf: String,
}

async fn context(state: &AppState, headers: &HeaderMap) -> Result<Context, Response> {
    let user = match super::me(State(state.clone()), headers.clone()).await {
        Ok(axum::Json(user)) => user,
        Err(error) if error.0 == StatusCode::UNAUTHORIZED => {
            return Err(web::redirect(headers, "/ord-manage/login"));
        }
        Err(_) => {
            return Err(failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not load your account.",
            ));
        }
    };
    let site = workspaces::current_workspace(state, user.id)
        .await
        .ok_or_else(|| web::redirect(headers, "/ord-manage/workspaces"))?;
    Ok(Context {
        user,
        workspace_id: site.id,
        csrf: web::csrf_token(headers, state.secure_cookies),
    })
}

fn failure(status: StatusCode, message: &str) -> Response {
    let message = web::escape(message);
    (status, Html(web::document("Plugins", "workspace-page", &format!(
        r#"<main><section class="card w-full"><h1>Plugins</h1><p class="message error" role="alert">{message}</p><p><a href="/ord-manage/plugins">Back to plugins</a></p></section></main>"#
    )))).into_response()
}

fn verify(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &Context,
    values: &Values,
) -> Result<(), Response> {
    let token = values.get("csrf").map_or("", String::as_str);
    if !web::valid_csrf(headers, token, state.secure_cookies) || token != ctx.csrf {
        return Err(failure(
            StatusCode::FORBIDDEN,
            "This form expired. Refresh and try again.",
        ));
    }
    Ok(())
}

async fn page(state: &AppState, ctx: &Context, title: &str, body: &str) -> Response {
    let content = web::workspace_content(state, &ctx.user, &ctx.csrf, title, body).await;
    (
        [(
            header::SET_COOKIE,
            web::csrf_cookie(&ctx.csrf, state.secure_cookies),
        )],
        Html(web::document(title, "workspace-page", &content)),
    )
        .into_response()
}

fn badge(status: &str) -> String {
    format!(r#"<span class="plugin-badge plugin-badge-{status}">{status}</span>"#)
}

async fn list(State(state): State<AppState>, headers: HeaderMap) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let plugins = discover();
    let states = match states(&state.pool, ctx.workspace_id).await {
        Ok(states) => states,
        Err(_) => HashMap::new(),
    };
    let cards = if plugins.is_empty() {
        r#"<section class="card"><h2>No plugins installed</h2><p>Add a folder to the <code>plugins/</code> directory with a <code>plugin.toml</code> manifest and a <code>plugin.wasm</code> entrypoint, or upload a ZIP below.</p></section>"#.to_owned()
    } else {
        plugins
            .iter()
            .map(|plugin| {
                let (active, _) = states.get(&plugin.id).cloned().unwrap_or((false, serde_json::Value::Null));
                let status = if !plugin.compatible {
                    "incompatible"
                } else if plugin.wasm.is_none() {
                    "broken"
                } else if active {
                    "active"
                } else {
                    "inactive"
                };
                let mut actions = String::new();
                let hidden = format!(r#"<input type="hidden" name="csrf" value="{}">"#, ctx.csrf);
                if plugin.compatible && plugin.wasm.is_some() {
                    if active {
                        actions.push_str(&format!(r#"<form method="post" action="/ord-manage/plugins/{}/deactivate">{hidden}<button class="secondary" type="submit">Deactivate</button></form>"#, plugin.id));
                    } else {
                        actions.push_str(&format!(r#"<form method="post" action="/ord-manage/plugins/{}/activate">{hidden}<button class="site-action" type="submit">Activate</button></form>"#, plugin.id));
                    }
                    if !plugin.settings_fields.is_empty() {
                        actions.push_str(&format!(r#"<a class="secondary" href="/ord-manage/plugins/{}/settings">Settings</a>"#, plugin.id));
                    }
                }
                actions.push_str(&format!(r#"<form method="post" action="/ord-manage/plugins/{}/uninstall" onsubmit="return confirm('Uninstall this plugin? Its files and settings will be removed.')">{hidden}<button class="secondary plugin-danger" type="submit">Uninstall</button></form>"#, plugin.id));
                let hooks = if plugin.hooks.is_empty() {
                    String::new()
                } else {
                    format!(
                        r#"<p class="plugin-hooks">{}</p>"#,
                        plugin
                            .hooks
                            .iter()
                            .map(|hook| format!("<code>{}</code>", web::escape(hook)))
                            .collect::<Vec<_>>()
                            .join(" ")
                    )
                };
                let note = if !plugin.compatible {
                    format!(
                        r#"<p class="field-hint">Requires Ord {} or newer — this install is {}.</p>"#,
                        web::escape(&plugin.min_ord_version),
                        env!("CARGO_PKG_VERSION")
                    )
                } else if plugin.wasm.is_none() {
                    r#"<p class="field-hint">The entrypoint could not be loaded — check plugin.wasm.</p>"#.to_owned()
                } else {
                    String::new()
                };
                format!(
                    r#"<article class="card plugin-card"><div class="plugin-card-head"><span class="workspace-avatar">{}</span><div class="min-w-0"><h2>{}</h2><p>{} · v{}{}</p></div>{}</div><p class="plugin-desc">{}</p>{hooks}{note}<div class="plugin-actions">{actions}</div></article>"#,
                    web::escape(&plugin.name.chars().next().unwrap_or('P').to_uppercase().to_string()),
                    web::escape(&plugin.name),
                    web::escape(&plugin.id),
                    web::escape(&plugin.version),
                    if plugin.author.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", web::escape(&plugin.author))
                    },
                    badge(status),
                    web::escape(&plugin.description),
                )
            })
            .collect::<Vec<_>>()
            .join("")
    };
    let token = ctx.csrf.clone();
    let body = format!(
        r#"<section class="w-full"><header class="mb-6 flex flex-wrap items-start justify-between gap-4"><div><h1>Plugins</h1><p class="text-slate-500">Extend this workspace with WebAssembly plugins.</p></div></header><section class="card mb-6"><h2>Install plugin</h2><p class="field-hint">Upload a plugin ZIP containing <code>plugin.toml</code> and <code>plugin.wasm</code>.</p><form method="post" action="/ord-manage/plugins/install" enctype="multipart/form-data" class="plugin-install"><input type="hidden" name="csrf" value="{token}"><input class="site-file" type="file" name="plugin" accept=".zip,application/zip" required><button class="site-action" type="submit">Install</button></form></section><div class="plugin-grid">{cards}</div></section>"#
    );
    Ok(page(&state, &ctx, "Plugins", &body).await)
}

fn unpack_zip(bytes: &[u8]) -> Result<String, &'static str> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|_| "That file is not a valid ZIP archive.")?;
    if archive.len() > MAX_ZIP_FILES {
        return Err("The archive contains too many files.");
    }
    // Find the manifest: at the zip root or inside a single top-level folder.
    let mut prefix = String::new();
    let mut found = false;
    for i in 0..archive.len() {
        let name = archive
            .by_index(i)
            .ok()
            .and_then(|file| file.enclosed_name().map(|p| p.to_owned()))
            .and_then(|p| p.to_str().map(str::to_owned));
        let Some(name) = name else { continue };
        if name == "plugin.toml" {
            prefix.clear();
            found = true;
            break;
        }
        if let Some(stripped) = name.strip_suffix("/plugin.toml")
            && stripped.bytes().all(|c| c != b'/')
        {
            prefix = format!("{stripped}/");
            found = true;
        }
    }
    if !found {
        return Err("No plugin.toml found in the archive.");
    }
    let manifest_text = {
        let mut file = archive
            .by_name(&format!("{prefix}plugin.toml"))
            .map_err(|_| "Could not read plugin.toml.")?;
        if file.size() > 64 * 1024 {
            return Err("plugin.toml is too large.");
        }
        let mut text = String::new();
        std::io::Read::read_to_string(&mut file, &mut text)
            .map_err(|_| "Could not read plugin.toml.")?;
        text
    };
    let manifest: Manifest =
        toml::from_str(&manifest_text).map_err(|_| "plugin.toml is not a valid manifest.")?;
    if !valid_id(&manifest.plugin.id) {
        return Err("The plugin id must be 2–64 lowercase letters, numbers, or hyphens.");
    }
    let target = dir().join(&manifest.plugin.id);
    if target.exists() {
        return Err("A plugin with this id is already installed — uninstall it first.");
    }
    std::fs::create_dir_all(&target).map_err(|_| "Could not create the plugin directory.")?;
    let result = (|| -> Result<(), &'static str> {
        for i in 0..archive.len() {
            let mut file = archive
                .by_index(i)
                .map_err(|_| "Could not read the archive.")?;
            let Some(name) = file.enclosed_name().map(|p| p.to_owned()) else {
                continue;
            };
            let Some(name) = name.to_str() else { continue };
            let Some(relative) = name.strip_prefix(&prefix) else {
                continue;
            };
            if relative.is_empty() {
                continue;
            }
            let path = target.join(relative);
            if file.is_dir() {
                std::fs::create_dir_all(&path).map_err(|_| "Could not create plugin folders.")?;
                continue;
            }
            if file.size() > MAX_FILE {
                return Err("The archive contains a file that is too large.");
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|_| "Could not create plugin folders.")?;
            }
            let mut out =
                std::fs::File::create(&path).map_err(|_| "Could not write plugin files.")?;
            std::io::copy(&mut file, &mut out).map_err(|_| "Could not write plugin files.")?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&target);
        return Err(result.unwrap_err());
    }
    if load_plugin(&target).is_none() {
        let _ = std::fs::remove_dir_all(&target);
        return Err("The manifest or plugin.wasm is invalid.");
    }
    Ok(manifest.plugin.id)
}

async fn install(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let mut token_ok = false;
    let mut uploaded: Option<Vec<u8>> = None;
    while let Ok(Some(field)) = multipart.next_field().await {
        match field.name() {
            Some("csrf") => {
                token_ok = field.text().await.is_ok_and(|v| v == ctx.csrf);
            }
            Some("plugin") => {
                let bytes = field.bytes().await.unwrap_or_default();
                uploaded = Some(bytes.to_vec());
            }
            _ => {}
        }
    }
    if !token_ok {
        return Err(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "The form expired. Try again.",
        ));
    }
    let Some(bytes) = uploaded else {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Choose a plugin ZIP to install.",
        ));
    };
    if bytes.len() > MAX_UPLOAD || bytes.is_empty() {
        return Err(failure(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The plugin ZIP is too large.",
        ));
    }
    match unpack_zip(&bytes) {
        Ok(id) => Ok(web::redirect(
            &headers,
            &format!("/ord-manage/plugins#{id}"),
        )),
        Err(error) => Err(failure(StatusCode::BAD_REQUEST, error)),
    }
}

async fn set_active(
    pool: &MySqlPool,
    workspace_id: u64,
    plugin_id: &str,
    active: bool,
) -> Result<(), sqlx::Error> {
    sqlx::query(&crate::db::sql("INSERT INTO workspace_plugins (workspace_id, plugin_id, active) VALUES (?, ?, ?) ON DUPLICATE KEY UPDATE active = VALUES(active)"))
        .bind(workspace_id).bind(plugin_id).bind(active).execute(pool).await?;
    Ok(())
}

async fn toggle(
    state: &AppState,
    headers: &HeaderMap,
    id: &str,
    values: &Values,
    active: bool,
) -> PageResult {
    let ctx = context(state, headers).await?;
    verify(state, headers, &ctx, values)?;
    if discover()
        .iter()
        .any(|p| p.id == id && p.compatible && p.wasm.is_some())
        || !active
    {
        let _ = set_active(&state.pool, ctx.workspace_id, id, active).await;
    }
    Ok(web::redirect(headers, "/ord-manage/plugins"))
}

async fn activate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(values): Form<Values>,
) -> PageResult {
    toggle(&state, &headers, &id, &values, true).await
}

async fn deactivate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(values): Form<Values>,
) -> PageResult {
    toggle(&state, &headers, &id, &values, false).await
}

async fn uninstall(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    if !valid_id(&id) {
        return Err(failure(StatusCode::NOT_FOUND, "Page not found."));
    }
    let _ = sqlx::query(&crate::db::sql(
        "DELETE FROM workspace_plugins WHERE workspace_id = ? AND plugin_id = ?",
    ))
    .bind(ctx.workspace_id)
    .bind(&id)
    .execute(&state.pool)
    .await;
    let _ = std::fs::remove_dir_all(dir().join(&id));
    Ok(web::redirect(&headers, "/ord-manage/plugins"))
}

async fn settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let Some(plugin) = discover().into_iter().find(|p| p.id == id) else {
        return Err(failure(StatusCode::NOT_FOUND, "Plugin not found."));
    };
    let saved: HashMap<String, String> = states(&state.pool, ctx.workspace_id)
        .await
        .ok()
        .and_then(|s| s.get(&id).map(|(_, v)| v.clone()))
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let has_media = plugin
        .settings_fields
        .iter()
        .any(|field| field.kind == "media");
    let media = if has_media {
        content::media_options(&state.pool, ctx.workspace_id).await
    } else {
        Vec::new()
    };
    let render_field = |field: &FieldDecl| {
        let value = saved.get(&field.key).map_or("", String::as_str);
        format!(
            "{}{}",
            content::field_input(&field.key, &field.label, &field.kind, value, false, &media),
            if field.hint.is_empty() {
                String::new()
            } else {
                format!(r#"<p class="field-hint">{}</p>"#, web::escape(&field.hint))
            }
        )
    };
    let mut sections: Vec<&str> = Vec::new();
    for field in &plugin.settings_fields {
        if !sections.contains(&field.section.as_str()) {
            sections.push(&field.section);
        }
    }
    sections.truncate(5);
    let fields = if sections.is_empty()
        || (sections.len() == 1 && sections[0].is_empty())
    {
        plugin.settings_fields.iter().map(&render_field).collect()
    } else {
        let selected = query.get("tab").map_or(0, |tab| {
            sections
                .iter()
                .position(|section| section.eq_ignore_ascii_case(tab))
                .unwrap_or(0)
        });
        let mut radios = String::new();
        let mut bar = String::new();
        let mut panels = String::new();
        for (i, section) in sections.iter().enumerate() {
            let tab = if section.is_empty() { "General" } else { section };
            radios.push_str(&format!(
                r#"<input class="sr-only" type="radio" name="settings-tabs" id="settings-tabs-{i}" form="_plugin-tabs"{}>"#,
                if i == selected { " checked" } else { "" }
            ));
            bar.push_str(&format!(
                r#"<label for="settings-tabs-{i}" role="tab">{}</label>"#,
                web::escape(tab)
            ));
            let section_fields = plugin
                .settings_fields
                .iter()
                .filter(|field| field.section == *section)
                .map(&render_field)
                .collect::<String>();
            panels.push_str(&format!(r#"<section class="plugin-tab-panel">{section_fields}</section>"#));
        }
        format!(
            r#"<div class="plugin-tabs">{radios}<div class="plugin-tab-bar" role="tablist">{bar}</div>{panels}</div>"#
        )
    };
    let token = ctx.csrf.clone();
    let name = web::escape(&plugin.name);
    let workspace_id = ctx.workspace_id;
    let mut body = format!(
        r#"<section class="card w-full"><p class="eyebrow">PLUGIN SETTINGS</p><h1>{name}</h1><form method="post" action="/ord-manage/plugins/{id}/settings"><input type="hidden" name="csrf" value="{token}"><input type="hidden" name="workspace_id" value="{workspace_id}">{fields}<button class="primary" type="submit">Save settings</button><p class="alternate"><a href="/ord-manage/plugins">Back to plugins</a></p></form></section>"#
    );
    if has_media {
        body.push_str(content::media_picker_dialog());
        body.push_str(r#"<script src="/assets/content.js" defer></script>"#);
    }
    Ok(page(&state, &ctx, "Plugins", &body).await)
}

async fn save_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let Some(plugin) = discover().into_iter().find(|p| p.id == id) else {
        return Err(failure(StatusCode::NOT_FOUND, "Plugin not found."));
    };
    let mut settings = serde_json::Map::new();
    for field in &plugin.settings_fields {
        if let Some(input) = values.get(&field.key)
            && content::valid_field_value(&field.kind, input)
        {
            settings.insert(
                field.key.clone(),
                serde_json::Value::String(content::field_stored_value(&field.kind, input)),
            );
        }
    }
    sqlx::query(&crate::db::sql("INSERT INTO workspace_plugins (workspace_id, plugin_id, active, settings) VALUES (?, ?, 1, ?) ON DUPLICATE KEY UPDATE settings = VALUES(settings)"))
        .bind(ctx.workspace_id).bind(&id).bind(serde_json::Value::Object(settings).to_string()).execute(&state.pool).await
        .map_err(|_| failure(StatusCode::INTERNAL_SERVER_ERROR, "Could not save settings."))?;
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/plugins/{id}/settings?saved=1"),
    ))
}

// ---------- public assets ----------

async fn asset(Path((id, file)): Path<(String, String)>) -> Response {
    if !valid_id(&id)
        || file.starts_with('/')
        || file.contains("..")
        || file.bytes().any(|c| c.is_ascii_control())
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = dir().join(&id).join("assets").join(&file);
    let Ok(meta) = std::fs::metadata(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !meta.is_file() || meta.len() > MAX_ASSET {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let content_type = match path.extension().and_then(|e| e.to_str()) {
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    };
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "public, max-age=60"),
        ],
        bytes,
    )
        .into_response()
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/ord-manage/plugins", get(list))
        .route(
            "/ord-manage/plugins/install",
            post(install).layer(DefaultBodyLimit::max(MAX_UPLOAD)),
        )
        .route("/ord-manage/plugins/{id}/activate", post(activate))
        .route("/ord-manage/plugins/{id}/deactivate", post(deactivate))
        .route("/ord-manage/plugins/{id}/uninstall", post(uninstall))
        .route(
            "/ord-manage/plugins/{id}/settings",
            get(settings).post(save_settings),
        )
        .route("/plugins/{id}/assets/{*file}", get(asset))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_plugin_ids() {
        assert!(valid_id("ord-seo"));
        assert!(!valid_id("A"));
        assert!(!valid_id("ord seo"));
        assert!(!valid_id("ord_seo"));
        assert!(!valid_id("a"));
    }

    #[test]
    fn checks_version_compatibility() {
        assert!(compatible("0.0.1"));
        assert!(compatible(env!("CARGO_PKG_VERSION")));
        assert!(!compatible("99.0.0"));
        assert!(compatible(""));
        assert!(!compatible("not-a-version"));
    }

    #[test]
    fn parses_manifest() {
        let manifest: Manifest = toml::from_str(
            r#"
            [plugin]
            id = "ord-seo"
            name = "Ord SEO"
            description = "SEO tools"
            version = "1.0.0"
            author = "Ord"
            min_ord_version = "0.1.0"

            [[nav]]
            label = "SEO"
            url = "/ord-manage/plugins/ord-seo/settings"

            [settings]
            fields = [ { key = "site_name", label = "Site name", kind = "text" } ]

            [[fields]]
            key = "seo_title"
            label = "SEO title"
            "#,
        )
        .unwrap();
        assert_eq!(manifest.plugin.id, "ord-seo");
        assert_eq!(manifest.nav.len(), 1);
        assert_eq!(manifest.settings.fields.len(), 1);
        assert_eq!(manifest.fields.len(), 1);
    }
}
