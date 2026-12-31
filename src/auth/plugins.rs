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

#[path = "ai.rs"]
mod ai;
pub(super) use ai::suggest_alt_texts;
#[path = "business_importer.rs"]
mod business_importer;
#[path = "forms.rs"]
pub(super) mod forms;
#[path = "mail.rs"]
pub(super) mod mail;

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
    "sitemap",
    "robots",
    "llms",
    "request.not_found",
    "not_found",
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
    pub id: String,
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
    default: String,
    #[serde(default)]
    hint: String,
    #[serde(default)]
    section: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    options: Vec<String>,
    #[serde(default)]
    group: String,
    #[serde(default)]
    group_hint: String,
}

impl FieldDecl {
    fn setting_value<'a>(&'a self, saved: &'a HashMap<String, String>) -> &'a str {
        saved.get(&self.key).map_or(&self.default, String::as_str)
    }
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
    native_ai: bool,
    native_importer: bool,
    native_forms: bool,
    native_mail: bool,
}

impl Plugin {
    fn ready(&self) -> bool {
        self.wasm.is_some()
            || self.native_ai
            || self.native_importer
            || self.native_forms
            || self.native_mail
    }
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
    let valid_fields = |fields: &Vec<FieldDecl>, settings: bool| {
        fields.len() <= (if settings { 64 } else { 32 })
            && fields.iter().all(|field| {
                (1..=60).contains(&field.key.len())
                    && field
                        .key
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                    && match field.kind.as_str() {
                        "select" => {
                            settings
                                && (1..=32).contains(&field.options.len())
                                && field.options.iter().all(|option| {
                                    (1..=80).contains(&option.chars().count())
                                        && !option.chars().any(char::is_control)
                                })
                        }
                        "collections" | "opening_hours" | "not_found_log" => {
                            settings && field.options.is_empty()
                        }
                        _ => {
                            field.options.is_empty()
                                && content::KINDS.iter().any(|(kind, _)| *kind == field.kind)
                        }
                    }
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
    if !valid_fields(&manifest.settings.fields, true)
        || !valid_fields(&manifest.fields, false)
        || !valid_assets
    {
        return None;
    }
    let native_ai = manifest.plugin.id == "ord-ai" && manifest.plugin.entrypoint == "ord:ai";
    let native_importer = manifest.plugin.id == "business-importer"
        && manifest.plugin.entrypoint == "ord:business-importer";
    let native_forms =
        manifest.plugin.id == "ord-forms" && manifest.plugin.entrypoint == "ord:forms";
    let native_mail = manifest.plugin.id == "ord-mail" && manifest.plugin.entrypoint == "ord:mail";
    let wasm = if native_ai || native_importer || native_forms || native_mail {
        None
    } else {
        crate::wasm::load(&path.join(&manifest.plugin.entrypoint))
    };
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
        native_ai,
        native_importer,
        native_forms,
        native_mail,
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
    sqlx::query(&crate::db::sql(
        "CREATE TABLE IF NOT EXISTS workspace_ai_credentials (
        workspace_id BIGINT UNSIGNED NOT NULL PRIMARY KEY,
        api_key VARCHAR(512) CHARACTER SET ascii NOT NULL
    ) ENGINE=InnoDB",
    ))
    .execute(pool)
    .await?;
    business_importer::initialize(pool).await?;
    forms::initialize(pool).await?;
    mail::initialize(pool).await?;
    super::not_found::initialize(pool).await?;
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
        .filter(|plugin| plugin.compatible && plugin.ready())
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
fn hook_html(
    plugins: &[(Plugin, serde_json::Value)],
    hook: &str,
    data: &serde_json::Value,
) -> String {
    let mut html = String::new();
    for (plugin, settings) in plugins {
        if let Some(output) = invoke(plugin, settings, hook, data) {
            if let Some(text) = output.as_str() {
                html.push_str(text);
            } else if let Some(text) = output.get("html").and_then(|v| v.as_str()) {
                html.push_str(text);
            }
        }
    }
    html
}

// Installed WASM plugins survive core updates. Give the existing SEO plugin
// its metadata settings but let ORD own the single CSP-authorized GA loader.
fn analytics_tag(settings: &mut serde_json::Value) -> Option<(String, web::AnalyticsNonce)> {
    let measurement = settings.as_object_mut()?.remove("google_analytics_id")?;
    let id = measurement.as_str()?.trim();
    let code = id.strip_prefix("G-")?;
    if code.is_empty() || id.len() > 32 || !code.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let cookie = match &settings["analytics_consent"] {
        serde_json::Value::Null | serde_json::Value::Bool(false) => "",
        serde_json::Value::String(value)
            if matches!(value.as_str(), "" | "0" | "false" | "off" | "no") =>
        {
            ""
        }
        _ => {
            let name = settings["analytics_consent_cookie"]
                .as_str()
                .unwrap_or("")
                .trim();
            if name.len() > 64
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
            {
                return None;
            }
            if name.is_empty() {
                "ord_marketing_consent"
            } else {
                name
            }
        }
    };
    let nonce = super::new_token();
    let loader = include_str!("../assets/js/analytics.js");
    Some((
        format!(
            r#"<script nonce="{nonce}" data-measurement="{id}" data-consent="{cookie}">{loader}</script>"#
        ),
        web::AnalyticsNonce(nonce),
    ))
}

pub(super) async fn theme_hooks(
    pool: &MySqlPool,
    workspace_id: u64,
    data: &serde_json::Value,
    page: &mut String,
) -> Option<web::AnalyticsNonce> {
    let mut plugins = active(pool, workspace_id).await;
    let mut nonce = None;
    if let Some(index) = page.find("</head>") {
        let tag = plugins
            .iter_mut()
            .find(|(plugin, _)| plugin.id == "ord-seo" && plugin.hooks.contains(&"theme.head"))
            .and_then(|(_, settings)| analytics_tag(settings));
        let mut head = hook_html(&plugins, "theme.head", data);
        if let Some((script, token)) = tag {
            head.push_str(&script);
            nonce = Some(token);
        }
        page.insert_str(index, &head);
    }
    if let Some(index) = page.rfind("</body>") {
        page.insert_str(index, &hook_html(&plugins, "theme.footer", data));
    }
    nonce
}

/// Keep plugin priority and the existing WASM hook contract for third-party
/// plugins. Ord SEO renders in bounded pages without a site-wide WASM payload.
pub(super) async fn sitemap_xml(
    pool: &MySqlPool,
    workspace_id: u64,
    request_base: &str,
    path: &str,
) -> Result<Option<String>, sqlx::Error> {
    use super::permalinks::sitemap;
    let mut legacy_data = None;
    for (plugin, settings) in active(pool, workspace_id).await {
        if !plugin.hooks.contains(&"sitemap") {
            continue;
        }
        if plugin.id == "ord-seo" {
            if settings["sitemap_enabled"] == "true" || settings["sitemap_enabled"] == true {
                return sitemap::render(pool, workspace_id, request_base, path, &settings).await;
            }
            continue;
        }
        if path != "/sitemap.xml" {
            continue;
        }
        let data = match &legacy_data {
            Some(data) => data,
            None => {
                legacy_data.insert(sitemap::legacy_data(pool, workspace_id, request_base).await?)
            }
        };
        if let Some(output) = invoke(&plugin, &settings, "sitemap", data) {
            let xml = output
                .as_str()
                .or_else(|| output.get("xml").and_then(|v| v.as_str()));
            if let Some(xml) = xml.filter(|xml| !xml.trim().is_empty()) {
                return Ok(Some(xml.to_owned()));
            }
        }
    }
    Ok(None)
}

// Don't advertise an unavailable sitemap on sites with indexing disabled.
// These settings are request-local. The saved checkbox remains unchanged.
async fn discovery_plugins(
    pool: &MySqlPool,
    workspace_id: u64,
    noindex: bool,
) -> Vec<(Plugin, serde_json::Value)> {
    let mut plugins = active(pool, workspace_id).await;
    if noindex {
        for (plugin, settings) in &mut plugins {
            if plugin.id == "ord-seo"
                && let Some(map) = settings.as_object_mut()
            {
                map.insert("sitemap_enabled".into(), serde_json::json!("false"));
            }
        }
    }
    plugins
}

/// First non-empty `robots` hook output — the robots.txt body.
pub(super) async fn robots_txt(
    pool: &MySqlPool,
    workspace_id: u64,
    data: &serde_json::Value,
    noindex: bool,
) -> Option<String> {
    for (plugin, settings) in discovery_plugins(pool, workspace_id, noindex).await {
        if !plugin.hooks.contains(&"robots") {
            continue;
        }
        if let Some(output) = invoke(&plugin, &settings, "robots", data) {
            let text = output
                .as_str()
                .or_else(|| output.get("text").and_then(|v| v.as_str()));
            if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
                return Some(text.to_owned());
            }
        }
    }
    None
}

pub(super) async fn not_found_monitors(
    pool: &MySqlPool,
    workspace_id: u64,
    data: &serde_json::Value,
) -> Vec<String> {
    let mut monitors = Vec::new();
    for (plugin, settings) in active(pool, workspace_id).await {
        if invoke(&plugin, &settings, "request.not_found", data).is_some_and(|output| {
            output.get("record").and_then(|value| value.as_bool()) == Some(true)
        }) {
            monitors.push(plugin.id);
        }
    }
    monitors
}

pub(super) async fn llms_txt(
    pool: &MySqlPool,
    workspace_id: u64,
    data: &serde_json::Value,
    noindex: bool,
) -> Option<String> {
    for (plugin, settings) in discovery_plugins(pool, workspace_id, noindex).await {
        if let Some(output) = invoke(&plugin, &settings, "llms", data)
            && let Some(text) = output.get("text").and_then(|value| value.as_str())
            && !text.trim().is_empty()
        {
            return Some(text.to_owned());
        }
    }
    None
}

/// First `not_found` hook override — e.g. a custom 404 page title.
pub(super) async fn not_found_title(
    pool: &MySqlPool,
    workspace_id: u64,
    data: &serde_json::Value,
) -> Option<String> {
    for (plugin, settings) in active(pool, workspace_id).await {
        if let Some(output) = invoke(&plugin, &settings, "not_found", data)
            && let Some(title) = output.get("title").and_then(|v| v.as_str())
            && !title.trim().is_empty()
        {
            return Some(title.to_owned());
        }
    }
    None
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
    let push = |items: &mut Vec<PluginNav>,
                id: String,
                label: String,
                url: String,
                children: Vec<(String, String)>| {
        if !items.iter().any(|existing| existing.url == url) {
            items.push(PluginNav {
                id,
                label,
                url,
                children,
            });
        }
    };
    for (plugin, settings) in active(pool, workspace_id).await {
        for item in &plugin.nav {
            let children = item
                .children
                .iter()
                .map(|child| (child.label.clone(), child.url.clone()))
                .collect();
            push(
                &mut items,
                plugin.id.clone(),
                item.label.clone(),
                item.url.clone(),
                children,
            );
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
                    push(&mut items, plugin.id.clone(), item.0, item.1, item.2);
                }
            }
        }
    }
    items
}

/// Dashboard widget HTML from `admin.dashboard` hooks.
pub(super) async fn dashboard_widgets(pool: &MySqlPool, workspace_id: u64) -> String {
    hook_html(
        &active(pool, workspace_id).await,
        "admin.dashboard",
        &serde_json::json!({}),
    )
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
                config: String::new(),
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

fn section_of(field: &FieldDecl) -> &str {
    if field.section.is_empty() {
        "General"
    } else {
        field.section.as_str()
    }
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

async fn page(
    state: &AppState,
    ctx: &Context,
    plugin: Option<&str>,
    title: &str,
    body: &str,
) -> Response {
    let content =
        web::workspace_content_for_plugin(state, &ctx.user, &ctx.csrf, title, body, plugin).await;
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
                } else if !plugin.ready() {
                    "broken"
                } else if active {
                    "active"
                } else {
                    "inactive"
                };
                let mut actions = String::new();
                let hidden = format!(r#"<input type="hidden" name="csrf" value="{}">"#, ctx.csrf);
                if plugin.compatible && plugin.ready() {
                    if active {
                        actions.push_str(&format!(r#"<form method="post" action="/ord-manage/plugins/{}/deactivate">{hidden}<button class="secondary" type="submit">Deactivate</button></form>"#, plugin.id));
                    } else {
                        actions.push_str(&format!(r#"<form method="post" action="/ord-manage/plugins/{}/activate">{hidden}<button class="site-action" type="submit">Activate</button></form>"#, plugin.id));
                    }
                    if plugin.native_ai && active {
                        actions.push_str(&format!(r#"<a class="secondary" href="/ord-manage/plugins/{}/generate">Generate</a>"#, plugin.id));
                    }
                    if !plugin.settings_fields.is_empty()
                        || plugin.native_importer
                        || plugin.native_forms
                        || plugin.native_mail
                    {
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
                } else if !plugin.ready() {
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
    Ok(page(&state, &ctx, None, "Plugins", &body).await)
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
        .any(|p| p.id == id && p.compatible && p.ready())
        || !active
    {
        let _ = set_active(&state.pool, ctx.workspace_id, id, active).await;
    }
    Ok(web::redirect(headers, "/ord-manage/plugins"))
}

async fn clear_not_found(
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
    let Some(field) = plugin
        .settings_fields
        .iter()
        .find(|field| field.kind == "not_found_log")
    else {
        return Err(failure(StatusCode::NOT_FOUND, "Page not found."));
    };
    super::not_found::clear(&state.pool, ctx.workspace_id, &id)
        .await
        .map_err(|_| {
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not clear the 404 log.",
            )
        })?;
    let tab = if field.section.is_empty() {
        String::new()
    } else {
        field
            .section
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_') {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect()
    };
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/plugins/{id}/settings?cleared=1&tab={tab}"),
    ))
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

fn opening_hours_value(opens: &str, closes: &str) -> Option<String> {
    let (opens, closes) = (opens.trim(), closes.trim());
    let valid_time = |value: &str| {
        let bytes = value.as_bytes();
        bytes.len() == 5
            && bytes[2] == b':'
            && [bytes[0], bytes[1], bytes[3], bytes[4]]
                .iter()
                .all(u8::is_ascii_digit)
            && &value[..2] < "24"
            && &value[3..] < "60"
    };
    if opens.is_empty() && closes.is_empty() {
        Some(String::new())
    } else if valid_time(opens) && valid_time(closes) {
        Some(format!("{opens}-{closes}"))
    } else {
        None
    }
}

fn settings_field_groups(
    fields: &[&FieldDecl],
    render_field: &impl Fn(&FieldDecl) -> String,
) -> String {
    let mut groups = Vec::new();
    for field in fields {
        if !groups.contains(&field.group.as_str()) {
            groups.push(field.group.as_str());
        }
    }
    let mut html = String::new();
    let mut number = 0;
    for group in groups {
        let members = fields
            .iter()
            .filter(|field| field.group == group)
            .collect::<Vec<_>>();
        if group.is_empty() {
            for field in members {
                html.push_str(&render_field(field));
            }
            continue;
        }
        number += 1;
        let hint = members
            .iter()
            .find(|field| !field.group_hint.is_empty())
            .map_or("", |field| field.group_hint.as_str());
        let inputs = members
            .iter()
            .map(|field| {
                format!(
                    r#"<div class="settings-field settings-field-{}">{}</div>"#,
                    web::escape(&field.kind),
                    render_field(field)
                )
            })
            .collect::<String>();
        html.push_str(&format!(
            r#"<fieldset class="settings-group"><legend><span class="settings-group-number" aria-hidden="true">{number:02}</span>{}</legend><p class="settings-group-hint">{}</p><div class="settings-field-grid">{inputs}</div></fieldset>"#,
            web::escape(group),
            web::escape(hint),
        ));
    }
    html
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
    if plugin.native_ai {
        return ai::settings_page(&state, &ctx, &query).await;
    }
    if plugin.native_importer {
        return business_importer::settings_page(&state, &ctx, &query).await;
    }
    if plugin.native_forms {
        return forms::settings_page(&state, &ctx).await;
    }
    if plugin.native_mail {
        return mail::settings_page(&state, &ctx, &query).await;
    }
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
    let collections = if plugin
        .settings_fields
        .iter()
        .any(|field| field.kind == "collections")
    {
        content::navigation(&state.pool, ctx.workspace_id)
            .await
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let monitor = if plugin
        .settings_fields
        .iter()
        .any(|field| field.kind == "not_found_log")
    {
        let notice = if query.get("cleared").map_or("", String::as_str) == "1" {
            "404 log cleared."
        } else {
            ""
        };
        let actions = format!(
            r#"<p class="monitor-actions"><button class="site-action" type="submit" form="{id}-nf-clear">Clear log</button></p>"#,
        );
        super::not_found::overview(&state.pool, ctx.workspace_id, &id, notice, &actions)
            .await
            .unwrap_or_else(|_| {
                r#"<p class="message error" role="alert">Could not load the 404 monitor.</p>"#
                    .into()
            })
    } else {
        String::new()
    };
    let render_field = |field: &FieldDecl| {
        let hint = if field.hint.is_empty() {
            String::new()
        } else {
            format!(r#"<p class="field-hint">{}</p>"#, web::escape(&field.hint))
        };
        if field.kind == "not_found_log" {
            return format!("{monitor}{hint}");
        }
        if field.kind == "collections" {
            let selected = saved.get(&field.key);
            let items = collections
                .iter()
                .map(|(id, name)| {
                    let checked = selected.map_or(true, |csv| {
                        csv.split(',').any(|part| part.trim() == id.to_string())
                    });
                    format!(
                        r#"<label class="content-checkbox" for="{key}-{id}"><input id="{key}-{id}" type="checkbox" name="{key}_{id}" value="true"{}> {}</label>"#,
                        if checked { " checked" } else { "" },
                        web::escape(name),
                        key = field.key,
                        id = id,
                    )
                })
                .collect::<String>();
            let items = if items.is_empty() {
                r#"<p class="field-hint">No collections yet.</p>"#.to_owned()
            } else {
                format!(r#"<div class="settings-checklist">{items}</div>"#)
            };
            let label = web::escape(&field.label);
            let key = &field.key;
            return format!(
                r#"<p class="content-media-label" id="{key}-label">{label} <span>Optional</span></p><div role="group" aria-labelledby="{key}-label">{items}</div>{hint}"#
            );
        }
        if field.kind == "select" {
            let value = saved.get(&field.key).map_or("", String::as_str);
            let options = field
                .options
                .iter()
                .map(|option| {
                    format!(
                        r#"<option value="{}"{}>{}</option>"#,
                        web::escape(option),
                        if option == value { " selected" } else { "" },
                        web::escape(option),
                    )
                })
                .collect::<String>();
            let label = web::escape(&field.label);
            let key = &field.key;
            return format!(
                r#"<label for="{key}">{label} (Optional)</label><div class="settings-select-wrap"><select class="settings-select" id="{key}" name="{key}"><option value="">Choose an option</option>{options}</select><svg viewBox="0 0 24 24" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg></div>{hint}"#
            );
        }
        if field.kind == "opening_hours" {
            let value = saved.get(&field.key).map_or("", String::as_str);
            let (opens, closes) = value.split_once('-').unwrap_or((value, ""));
            let label = web::escape(&field.label);
            let key = &field.key;
            return format!(
                r#"<div class="settings-hours" role="group" aria-label="{label} opening hours"><span class="settings-hours-day">{label}</span><label for="{key}_opens"><span>Opens</span><input type="time" id="{key}_opens" name="{key}_opens" value="{}" aria-label="{label} opens"></label><label for="{key}_closes"><span>Closes</span><input type="time" id="{key}_closes" name="{key}_closes" value="{}" aria-label="{label} closes"></label></div>{hint}"#,
                web::escape(opens.trim()),
                web::escape(closes.trim()),
            );
        }
        let value = field.setting_value(&saved);
        format!(
            "{}{}",
            content::field_input(
                &field.key,
                &field.label,
                &field.kind,
                value,
                false,
                &media,
                &[]
            ),
            hint
        )
    };
    let mut sections: Vec<&str> = Vec::new();
    for field in &plugin.settings_fields {
        let section = if field.section.is_empty() {
            "General"
        } else {
            field.section.as_str()
        };
        if !sections.contains(&section) {
            sections.push(section);
        }
    }
    sections.truncate(12);
    let mut view_links = String::new();
    for (hook, path) in [
        ("sitemap", "/sitemap.xml"),
        ("robots", "/robots.txt"),
        ("llms", "/llms.txt"),
    ] {
        if plugin.hooks.contains(&hook) {
            view_links.push_str(&format!(
                r#"<a class="settings-sitemap-link" href="{path}" target="_blank" rel="noopener"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M14 3h7v7M21 3 10 14M21 14v6H3V3h6"/></svg>View {path}</a>"#
            ));
        }
    }
    let mut tab_rail = String::new();
    let fields = if sections.is_empty() || (sections.len() == 1 && sections[0].is_empty()) {
        format!(
            "{}{view_links}",
            settings_field_groups(
                &plugin.settings_fields.iter().collect::<Vec<_>>(),
                &render_field,
            )
        )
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
        let mut last_category = "";
        for (i, section) in sections.iter().enumerate() {
            let tab = section;
            let category = plugin
                .settings_fields
                .iter()
                .find(|field| section_of(field) == *section && !field.category.is_empty())
                .map_or("", |field| field.category.as_str());
            if !category.is_empty() && category != last_category {
                bar.push_str(&format!(
                    r#"<p class="settings-tab-category">{}</p>"#,
                    web::escape(category)
                ));
            }
            last_category = category;
            let icon = if tab.eq_ignore_ascii_case("social") {
                r#"<circle cx="18" cy="5" r="3"/><circle cx="6" cy="12" r="3"/><circle cx="18" cy="19" r="3"/><path d="m8.6 10.5 6.8-4M8.6 13.5l6.8 4"/>"#
            } else if tab.eq_ignore_ascii_case("structured data") {
                r#"<path d="m7 6-6 6 6 6m10-12 6 6-6 6M14 4l-4 16"/>"#
            } else if tab.eq_ignore_ascii_case("breadcrumbs") {
                r#"<path d="M3 5h6v6H3zM15 13h6v6h-6zM6 11v5h9m-3-3 3 3-3 3"/>"#
            } else if tab.eq_ignore_ascii_case("404 monitor") {
                r#"<path d="M3 3h18v14H3zM8 21h8m-4-4v4M6 10h3l2-4 3 8 2-4h2"/>"#
            } else {
                r#"<path d="M4 7h9m4 0h3M4 17h3m4 0h9"/><circle cx="15" cy="7" r="2"/><circle cx="9" cy="17" r="2"/>"#
            };
            radios.push_str(&format!(
                r#"<input class="sr-only" type="radio" name="tab" id="settings-tabs-{i}" value="{}" form="settings-form"{}>"#,
                web::escape(section),
                if i == selected { " checked" } else { "" }
            ));
            let on = plugin.settings_fields.iter().any(|field| {
                section_of(field) == *section
                    && field.kind == "boolean"
                    && matches!(
                        saved.get(&field.key).map_or("", String::as_str),
                        "true" | "1" | "on" | "yes"
                    )
            });
            let dot = if on {
                r#"<span class="settings-tab-dot" title="Enabled"></span>"#
            } else {
                ""
            };
            bar.push_str(&format!(
                r#"<label for="settings-tabs-{i}"><svg class="settings-tab-icon" viewBox="0 0 24 24" aria-hidden="true">{icon}</svg><span>{}</span>{dot}<svg class="settings-tab-chevron" viewBox="0 0 24 24" aria-hidden="true"><path d="m9 5 7 7-7 7"/></svg></label>"#,
                web::escape(tab)
            ));
            let section_fields = plugin
                .settings_fields
                .iter()
                .filter(|field| section_of(field) == *section)
                .collect::<Vec<_>>();
            let section_fields = settings_field_groups(&section_fields, &render_field);
            panels.push_str(&format!(
                r#"<section class="settings-tab-panel">{section_fields}</section>"#
            ));
        }
        if !view_links.is_empty() {
            view_links = format!(r#"<p class="settings-tab-category">View files</p>{view_links}"#);
        }
        tab_rail = format!(
            r#"{radios}<nav class="settings-tab-bar" aria-label="{} settings"><div class="settings-tab-heading"><span class="settings-plugin-icon"><svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 3v4m0 10v4M3 12h4m10 0h4M5.6 5.6l2.8 2.8m7.2 7.2 2.8 2.8M5.6 18.4l2.8-2.8m7.2-7.2 2.8-2.8"/><circle cx="12" cy="12" r="3"/></svg></span><div><strong>{}</strong><span>Plugin settings</span></div></div>{bar}{view_links}</nav>"#,
            web::escape(&plugin.name),
            web::escape(&plugin.name)
        );
        format!(r#"<div class="settings-tab-panels">{panels}</div>"#)
    };
    let token = ctx.csrf.clone();
    let name = web::escape(&plugin.name);
    let workspace_id = ctx.workspace_id;
    let card = format!(
        r#"<section class="card w-full plugin-settings-card"><p class="eyebrow">PLUGIN SETTINGS</p><h1>{name}</h1><form id="settings-form" method="post" action="/ord-manage/plugins/{id}/settings"><input type="hidden" name="csrf" value="{token}"><input type="hidden" name="workspace_id" value="{workspace_id}">{fields}<div class="settings-form-actions"><button class="primary" type="submit">Save settings</button></div></form></section>"#
    );
    let mut body = if tab_rail.is_empty() {
        card
    } else {
        format!(r#"<div class="settings-layout">{tab_rail}{card}</div>"#)
    };
    if plugin
        .settings_fields
        .iter()
        .any(|field| field.kind == "not_found_log")
    {
        body.push_str(&format!(
            r#"<form id="{id}-nf-clear" method="post" action="/ord-manage/plugins/{id}/not-found/clear" hidden><input type="hidden" name="csrf" value="{}"></form>"#,
            ctx.csrf
        ));
    }
    if has_media {
        body.push_str(content::media_picker_dialog());
        body.push_str(r#"<script src="/assets/content.js" defer></script>"#);
    }
    Ok(page(&state, &ctx, Some(id.as_str()), "Plugins", &body).await)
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
    if plugin.native_ai {
        return ai::save_settings(&state, &headers, &ctx, &values).await;
    }
    if plugin.native_importer {
        return business_importer::save_settings(&state, &headers, &ctx, &values).await;
    }
    if plugin.native_forms {
        return forms::save_settings(&state, &headers, &ctx, &values).await;
    }
    if plugin.native_mail {
        return mail::save_settings(&state, &headers, &ctx, &values).await;
    }
    let collections = if plugin
        .settings_fields
        .iter()
        .any(|field| field.kind == "collections")
    {
        content::navigation(&state.pool, ctx.workspace_id)
            .await
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut settings = serde_json::Map::new();
    for field in &plugin.settings_fields {
        if field.kind == "not_found_log" {
            continue;
        }
        if field.kind == "opening_hours" {
            let opens = values
                .get(&format!("{}_opens", field.key))
                .map_or("", String::as_str);
            let closes = values
                .get(&format!("{}_closes", field.key))
                .map_or("", String::as_str);
            let value = opening_hours_value(opens, closes).ok_or_else(|| {
                failure(
                    StatusCode::BAD_REQUEST,
                    &format!(
                        "Enter both opening and closing times for {}, or leave both empty for a closed day.",
                        field.label
                    ),
                )
            })?;
            settings.insert(field.key.clone(), serde_json::Value::String(value));
            continue;
        }
        if field.kind == "collections" {
            let picked = collections
                .iter()
                .filter(|(id, _)| values.contains_key(&format!("{}_{id}", field.key)))
                .map(|(id, _)| id.to_string())
                .collect::<Vec<_>>()
                .join(",");
            settings.insert(field.key.clone(), serde_json::Value::String(picked));
            continue;
        }
        if field.kind == "select" {
            if let Some(input) = values.get(&field.key)
                && (input.is_empty() || field.options.iter().any(|option| option == input))
            {
                settings.insert(field.key.clone(), serde_json::Value::String(input.clone()));
            }
            continue;
        }
        if field.kind == "boolean" {
            let input = values.get(&field.key).map_or("", String::as_str);
            settings.insert(
                field.key.clone(),
                serde_json::Value::String(content::field_stored_value("boolean", input, &[])),
            );
            continue;
        }
        if let Some(input) = values.get(&field.key)
            && content::valid_field_value(&field.kind, input, &[])
        {
            settings.insert(
                field.key.clone(),
                serde_json::Value::String(content::field_stored_value(&field.kind, input, &[])),
            );
        }
    }
    sqlx::query(&crate::db::sql("INSERT INTO workspace_plugins (workspace_id, plugin_id, active, settings) VALUES (?, ?, 1, ?) ON DUPLICATE KEY UPDATE settings = VALUES(settings)"))
        .bind(ctx.workspace_id).bind(&id).bind(serde_json::Value::Object(settings).to_string()).execute(&state.pool).await
        .map_err(|_| failure(StatusCode::INTERNAL_SERVER_ERROR, "Could not save settings."))?;
    let tab = values.get("tab").map_or("", String::as_str);
    let tab = plugin
        .settings_fields
        .iter()
        .map(section_of)
        .any(|section| section == tab)
        .then_some(tab)
        .unwrap_or("");
    let mut target = format!("/ord-manage/plugins/{id}/settings?saved=1");
    if !tab.is_empty() {
        let encoded: String = tab
            .bytes()
            .flat_map(|b| {
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_') {
                    vec![b as char]
                } else {
                    format!("%{b:02X}").chars().collect()
                }
            })
            .collect();
        target.push_str(&format!("&tab={encoded}"));
    }
    Ok(web::redirect(&headers, &target))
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
        .merge(ai::routes())
        .merge(business_importer::routes())
        .merge(forms::routes())
        .merge(mail::routes())
        .route("/ord-manage/plugins", get(list))
        .route(
            "/ord-manage/plugins/install",
            post(install).layer(DefaultBodyLimit::max(MAX_UPLOAD)),
        )
        .route("/ord-manage/plugins/{id}/activate", post(activate))
        .route(
            "/ord-manage/plugins/{id}/not-found/clear",
            post(clear_not_found),
        )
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
    fn consent_settings_defaults_match_the_banner_and_preserve_explicit_choices() {
        let plugin = load_plugin(std::path::Path::new("plugins/ord-consent")).expect("Ord Consent");
        for key in ["banner_enabled", "reopen_enabled"] {
            let field = plugin
                .settings_fields
                .iter()
                .find(|field| field.key == key)
                .unwrap();
            let mut saved = HashMap::new();
            let input = |saved: &HashMap<String, String>| {
                content::field_input(
                    &field.key,
                    &field.label,
                    &field.kind,
                    field.setting_value(saved),
                    false,
                    &[],
                    &[],
                )
            };
            assert!(input(&saved).contains(" checked"));
            saved.insert(key.to_owned(), "false".to_owned());
            assert!(!input(&saved).contains(" checked"));
            saved.insert(key.to_owned(), "true".to_owned());
            assert!(input(&saved).contains(" checked"));
        }
    }

    #[test]
    fn analytics_loader_is_unique_and_keeps_seo_metadata() {
        let plugin = load_plugin(std::path::Path::new("plugins/ord-seo")).unwrap();
        let mut settings = serde_json::json!({
            "google_analytics_id": " G-TEST123456 ",
            "analytics_consent": "true",
            "google_verification": "verify-site"
        });
        let (script, nonce) = analytics_tag(&mut settings).unwrap();
        assert!(script.contains(&format!(r#"nonce="{}""#, nonce.0)));
        assert!(
            script.contains(
                r#"data-measurement="G-TEST123456" data-consent="ord_marketing_consent""#
            )
        );
        let head = hook_html(
            &[(plugin, settings)],
            "theme.head",
            &serde_json::json!({"title":"Test","fields":{}}),
        );
        assert!(head.contains("verify-site"));
        assert!(!head.contains("gtag"));
        assert!(!head.contains("G-TEST123456"));
    }

    #[test]
    fn analytics_validates_settings_and_uses_fresh_nonces() {
        let mut settings = serde_json::json!({"google_analytics_id":"G-TEST123456", "analytics_consent":true,"analytics_consent_cookie":"custom.1"});
        let (first, a) = analytics_tag(&mut settings.clone()).unwrap();
        assert!(first.contains(r#"data-consent="custom.1""#));
        settings["analytics_consent"] = serde_json::json!("false");
        let (second, b) = analytics_tag(&mut settings.clone()).unwrap();
        assert!(second.contains(r#"data-consent="""#));
        assert_ne!(a.0, b.0);
        for mut invalid in [
            serde_json::json!({}),
            serde_json::json!({"google_analytics_id":"G-"}),
            serde_json::json!({"google_analytics_id":"G-ABC\" onerror=alert(1)"}),
            serde_json::json!({"google_analytics_id":"G-ABC","analytics_consent":"true","analytics_consent_cookie":"bad;name"}),
        ] {
            assert!(analytics_tag(&mut invalid).is_none());
            assert!(invalid.get("google_analytics_id").is_none());
        }
    }

    #[test]
    fn bundled_seo_plugin_loads_and_registers_hooks() {
        let plugin = load_plugin(std::path::Path::new("plugins/ord-seo")).expect("Ord SEO");
        assert!(plugin.compatible && plugin.wasm.is_some());
        assert!(plugin.hooks.contains(&"theme.head"));
    }

    #[test]
    fn bundled_business_importer_uses_a_separate_native_bridge() {
        let plugin = load_plugin(std::path::Path::new("plugins/business-importer"))
            .expect("Business Importer");
        assert!(plugin.compatible && plugin.ready() && plugin.native_importer);
        assert!(!plugin.native_ai);
        assert!(plugin.wasm.is_none());
        assert!(plugin.hooks.is_empty());
        assert_eq!(plugin.nav[0].url, "/ord-manage/plugins/business-importer");
    }

    #[test]
    fn bundled_ai_plugin_uses_only_the_native_bridge() {
        let plugin = load_plugin(std::path::Path::new("plugins/ord-ai")).expect("Ord AI");
        assert!(plugin.compatible && plugin.ready() && plugin.native_ai);
        assert!(plugin.wasm.is_none());
        assert!(plugin.hooks.is_empty());
        assert_eq!(plugin.nav[0].url, "/ord-manage/plugins/ord-ai/generate");
        assert!(
            plugin
                .settings_fields
                .iter()
                .all(|field| field.key != "api_key")
        );
    }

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
    fn opening_hours_preserve_ranges_and_reject_incomplete_times() {
        assert_eq!(opening_hours_value("", ""), Some(String::new()));
        assert_eq!(
            opening_hours_value(" 09:00 ", "18:30"),
            Some("09:00-18:30".into())
        );
        assert_eq!(
            opening_hours_value("22:00", "02:00"),
            Some("22:00-02:00".into())
        );
        for (opens, closes) in [
            ("09:00", ""),
            ("", "18:00"),
            ("24:00", "18:00"),
            ("09:60", "18:00"),
            ("9:00", "18:00"),
            ("09:00:00", "18:00"),
            ("hello", "18:00"),
            ("09:00", "18:99"),
        ] {
            assert_eq!(opening_hours_value(opens, closes), None);
        }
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
