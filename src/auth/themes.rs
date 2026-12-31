use super::{AppState, User, content, web, workspaces};
use axum::{
    Form, Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use sqlx::{MySqlPool, Row};
use std::{collections::HashMap, path::PathBuf};

pub(super) type Values = HashMap<String, String>;
pub(super) type PageResult = Result<Response, Response>;

const MAX_PART: usize = 65536;
const PARTS: [(&str, &str); 6] = [
    ("page", "page.html"),
    ("not_found", "404.html"),
    ("post", "post.html"),
    ("header", "header.html"),
    ("footer", "footer.html"),
    ("stylesheet", "style.css"),
];

fn dir() -> PathBuf {
    PathBuf::from(std::env::var("ORD_THEMES_DIR").unwrap_or_else(|_| "themes".into()))
}

fn theme_dir(slug: &str) -> PathBuf {
    dir().join(slug)
}

pub(super) fn valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 60
        && slug.as_bytes()[0].is_ascii_lowercase()
        && slug
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn theme_name(css: &str, slug: &str) -> String {
    css.lines()
        .take(20)
        .find_map(|line| {
            line.trim()
                .strip_prefix("Theme Name:")
                .map(str::trim)
                .filter(|name| {
                    !name.is_empty()
                        && name.chars().count() <= 80
                        && !name.chars().any(|c| c.is_control() || c == '<')
                })
                .map(str::to_owned)
        })
        .unwrap_or_else(|| slug.to_owned())
}

fn read_part(slug: &str, file: &str) -> Option<String> {
    read_part_at(&theme_dir(slug), file)
}

fn read_part_at(dir: &std::path::Path, file: &str) -> Option<String> {
    let path = dir.join(file);
    let bytes = std::fs::read(path).ok()?;
    (bytes.len() <= MAX_PART)
        .then(|| String::from_utf8(bytes).ok())
        .flatten()
        .filter(|text| {
            !text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        })
}

fn valid_collection_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && slug.as_bytes()[0].is_ascii_lowercase()
        && slug
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn load_theme(slug: &str) -> Option<Theme> {
    if !valid_slug(slug) {
        return None;
    }
    load_theme_at(&theme_dir(slug), slug)
}

fn load_theme_at(dir: &std::path::Path, slug: &str) -> Option<Theme> {
    let mut posts = HashMap::new();
    let mut blocks = HashMap::new();
    if let Ok(files) = std::fs::read_dir(dir) {
        for file in files.flatten() {
            let Some(name) = file.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if let Some(collection) = name
                .strip_prefix("post-")
                .and_then(|name| name.strip_suffix(".html"))
            {
                if valid_collection_slug(collection)
                    && let Some(template) = read_part_at(dir, &name)
                {
                    posts.insert(collection.to_owned(), template);
                }
            } else if let Some(block) = name
                .strip_prefix("block-")
                .and_then(|name| name.strip_suffix(".html"))
            {
                if valid_collection_slug(block)
                    && let Some(template) = read_part_at(dir, &name)
                {
                    blocks.insert(block.to_owned(), template);
                }
            }
        }
    }
    // `blocks/<type>.html` partials live in their own folder and take
    // precedence over the flat `block-<type>.html` convention.
    if let Ok(files) = std::fs::read_dir(dir.join("blocks")) {
        for file in files.flatten() {
            let Some(name) = file.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Some(block) = name.strip_suffix(".html") else {
                continue;
            };
            if valid_collection_slug(block)
                && let Some(template) = read_part_at(dir, &format!("blocks/{name}"))
            {
                blocks.insert(block.to_owned(), template);
            }
        }
    }
    let css = read_part_at(dir, "style.css").unwrap_or_default();
    Some(Theme {
        slug: slug.to_owned(),
        name: theme_name(&css, slug),
        page: read_part_at(dir, "page.html")?,
        not_found: read_part_at(dir, "404.html"),
        post: read_part_at(dir, "post.html")?,
        posts,
        blocks,
        header: read_part_at(dir, "header.html").unwrap_or_default(),
        footer: read_part_at(dir, "footer.html").unwrap_or_default(),
        has_css: !css.is_empty(),
    })
}

pub(super) fn installed() -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(dir()) else {
        return Vec::new();
    };
    let mut themes: Vec<(String, String)> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| {
            let slug = entry.file_name().to_str()?.to_owned();
            let theme = load_theme(&slug)?;
            Some((slug, theme.name))
        })
        .collect();
    themes.sort();
    themes
}

const STARTER_PAGE: &str = r#"<!doctype html>
<html lang="{{language}}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
{{robots}}<title>{{title}} · {{site_title}}</title>
{{stylesheet}}</head>
<body>
{{header}}
<main class="site-main">{{content}}</main>
{{footer}}
</body>
</html>
"#;

const STARTER_404: &str = r#"<!doctype html>
<html lang="{{language}}">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex">
<title>{{title}} · {{site_title}}</title>
{{stylesheet}}</head>
<body>
{{header}}
<main class="site-main">
<article class="not-found">
<p class="eyebrow">404</p>
<h1>{{title}}</h1>
<p>The page you are looking for does not exist.</p>
<p><a class="more-link" href="/">Back to {{site_title}}</a></p>
</article>
</main>
{{footer}}
</body>
</html>
"#;

const STARTER_POST: &str = r#"<article class="post">
<p class="eyebrow">{{site_title}}</p>
<h1>{{title}}</h1>
{{content}}
</article>
<nav class="more-posts" aria-label="More posts">{{#each entries}}<a class="more-link" href="{{url}}">{{title}}</a>{{/each}}</nav>
"#;

const STARTER_HEADER: &str = r#"<header class="site-header"><a class="site-brand" href="/">{{site_title}}</a><nav><a href="/">Home</a></nav></header>
"#;

const STARTER_FOOTER: &str = r#"<footer class="site-footer"><p>© {{site_title}}</p></footer>
"#;

const STARTER_CSS: &str = r#"/*
Theme Name: Classic
Description: The ORD starter theme. Copy this folder to create your own theme.
*/
body { margin: 0; font-family: system-ui, sans-serif; color: #141827; background: #f8f9fc; line-height: 1.7; }
a { color: #5955da; }
.site-header { display: flex; align-items: center; justify-content: space-between; padding: 20px 6%; background: #141827; }
.site-header a { color: #fff; text-decoration: none; }
.site-brand { font-weight: 700; font-size: 20px; }
.site-header nav { display: flex; gap: 20px; }
.site-main { max-width: 760px; margin: 0 auto; padding: 56px 24px; }
.post { background: #fff; border: 1px solid #dce1e8; border-radius: 12px; padding: 40px; }
.post h1 { font-size: 36px; margin: 0 0 16px; }
.eyebrow { color: #60697a; font-size: 12px; font-weight: 700; letter-spacing: 1.5px; text-transform: uppercase; margin: 0 0 10px; }
.post dt { color: #60697a; font-size: 13px; font-weight: 600; margin-top: 22px; }
.post dd { margin: 4px 0 0; font-size: 16px; white-space: pre-wrap; }
.site-footer { padding: 24px 6%; color: #60697a; font-size: 13px; border-top: 1px solid #dce1e8; }
.more-posts { display: flex; flex-direction: column; gap: 10px; margin-top: 24px; }
.more-link { background: #fff; border: 1px solid #dce1e8; border-radius: 8px; padding: 14px 18px; font-weight: 600; text-decoration: none; }
"#;

pub(super) async fn initialize(pool: &MySqlPool) -> Result<(), sqlx::Error> {
    for (slug, file, contents) in [
        ("classic", "page.html", STARTER_PAGE),
        ("classic", "404.html", STARTER_404),
        ("classic", "post.html", STARTER_POST),
        ("classic", "header.html", STARTER_HEADER),
        ("classic", "footer.html", STARTER_FOOTER),
        ("classic", "style.css", STARTER_CSS),
    ] {
        let path = theme_dir(slug).join(file);
        if !path.exists() {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(path, contents);
        }
    }
    for (table, column, statement) in [
        (
            "workspaces",
            "theme",
            "ALTER TABLE workspaces ADD COLUMN theme VARCHAR(60) CHARACTER SET ascii NULL",
        ),
        (
            "content_types",
            "theme",
            "ALTER TABLE content_types ADD COLUMN theme VARCHAR(60) CHARACTER SET ascii NULL",
        ),
    ] {
        let exists: i64 = sqlx::query_scalar(&crate::db::sql("SELECT COUNT(*) FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = ? AND COLUMN_NAME = ?"))
            .bind(crate::db::table(table))
            .bind(column)
            .fetch_one(pool)
            .await?;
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
        .route("/ord-manage/themes", get(list))
        .route("/ord-manage/themes/{slug}", get(show))
        .route("/ord-manage/themes/{slug}/activate", post(activate))
        .route("/ord-manage/themes/{slug}/rename", post(rename))
        .route("/themes/{slug}/style.css", get(stylesheet))
        .route("/themes/{slug}/assets/{*path}", get(theme_asset))
}

pub(super) struct Theme {
    pub(super) slug: String,
    name: String,
    pub(super) page: String,
    pub(super) not_found: Option<String>,
    pub(super) post: String,
    pub(super) posts: HashMap<String, String>,
    /// `block-<type>.html` partials used to render `blocks` field content.
    pub(super) blocks: HashMap<String, String>,
    pub(super) header: String,
    pub(super) footer: String,
    has_css: bool,
}

impl Theme {
    /// Opt in to a dedicated homepage results template for non-empty ?q= requests.
    pub(super) fn select_search(&mut self) -> bool {
        let Some(template) = read_part(&self.slug, "search.html").filter(|s| !s.trim().is_empty())
        else {
            return false;
        };
        self.post = template;
        self.posts.clear();
        true
    }
}

pub(super) async fn resolved_theme(
    pool: &MySqlPool,
    workspace_id: u64,
    collection_theme: Option<String>,
) -> Option<Theme> {
    if let Some(slug) = collection_theme
        && let Some(theme) = load_theme(&slug)
    {
        return Some(theme);
    }
    let workspace_theme: Option<String> =
        sqlx::query_scalar(&crate::db::sql("SELECT theme FROM workspaces WHERE id = ?"))
            .bind(workspace_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .flatten();
    workspace_theme.and_then(|slug| load_theme(&slug))
}

pub(super) struct Entry {
    pub(super) vars: Values,
    pub(super) fields: Values,
    pub(super) collection: Option<CollectionQuery>,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct CollectionFilter {
    pub(super) key: String,
    pub(super) negated: bool,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct CollectionQuery {
    pub(super) slug: String,
    pub(super) alphabetical: bool,
    pub(super) daily: bool,
    pub(super) limit: u8,
    pub(super) skip: u16,
    pub(super) filter: Option<CollectionFilter>,
    pub(super) related: bool,
    pub(super) nonempty: bool,
    pub(super) hidden: bool,
    pub(super) match_title: Option<String>,
    pub(super) match_field: Option<String>,
    pub(super) same_field: Option<String>,
    pub(super) search_fields: Vec<String>,
    pub(super) paginated: bool,
}

impl CollectionQuery {
    fn parse(name: &str) -> Option<Self> {
        let mut parts = name.strip_prefix("collection:")?.split_whitespace();
        let slug = parts.next()?;
        let mut alphabetical = false;
        let mut daily = false;
        let mut limit = 50;
        let mut skip = 0;
        let mut filter = None;
        let mut related = false;
        let mut nonempty = false;
        let mut hidden = false;
        let mut match_title = None;
        let mut match_field = None;
        let mut same_field = None;
        let mut search_fields = Vec::new();
        let mut paginated = false;
        let mut has_limit = false;
        let mut has_skip = false;
        for option in parts {
            if option == "paginate" && !paginated {
                paginated = true;
            } else if option == "related" && !related {
                related = true;
            } else if option == "nonempty" && !nonempty {
                nonempty = true;
            } else if option == "hidden" && !hidden {
                hidden = true;
            } else if option == "sort:daily" && !daily && !alphabetical {
                daily = true;
            } else if option == "sort:title" && !alphabetical && !daily {
                alphabetical = true;
            } else if let Some(value) = option.strip_prefix("limit:") {
                let parsed = value.parse::<u8>().ok()?;
                if parsed == 0 || parsed > 50 || has_limit {
                    return None;
                }
                limit = parsed;
                has_limit = true;
            } else if let Some(value) = option.strip_prefix("skip:") {
                let parsed = value.parse::<u16>().ok()?;
                if has_skip {
                    return None;
                }
                skip = parsed;
                has_skip = true;
            } else if let Some(keys) = option.strip_prefix("search:") {
                if !search_fields.is_empty() {
                    return None;
                }
                for key in keys.split(',') {
                    if search_fields.len() == 8 || !content::valid_key(key, b'_') {
                        return None;
                    }
                    search_fields.push(key.to_owned());
                }
            } else if let Some(key) = option.strip_prefix("match:") {
                if match_title.is_some() || !content::valid_key(key, b'_') {
                    return None;
                }
                match_title = Some(key.to_owned());
            } else if let Some(key) = option.strip_prefix("matchfield:") {
                if match_field.is_some() || !content::valid_key(key, b'_') {
                    return None;
                }
                match_field = Some(key.to_owned());
            } else if let Some(key) = option.strip_prefix("same:") {
                if same_field.is_some() || !content::valid_key(key, b'_') {
                    return None;
                }
                same_field = Some(key.to_owned());
            } else {
                let key = option.strip_prefix("where:")?;
                let (negated, key) = match key.strip_prefix('!') {
                    Some(rest) => (true, rest),
                    None => (false, key),
                };
                if filter.is_some() || !content::valid_key(key, b'_') {
                    return None;
                }
                filter = Some(CollectionFilter {
                    key: key.into(),
                    negated,
                });
            }
        }
        if (paginated && has_skip)
            || (daily && (paginated || has_skip || !search_fields.is_empty()))
        {
            return None;
        }
        Some(Self {
            slug: slug.into(),
            alphabetical,
            daily,
            limit,
            skip,
            filter,
            related,
            nonempty,
            hidden,
            match_title,
            match_field,
            same_field,
            search_fields,
            paginated,
        })
    }

    pub(super) fn order_by(&self) -> &'static str {
        if self.alphabetical {
            "e.title ASC, e.id ASC"
        } else {
            "e.updated_at DESC, e.id DESC"
        }
    }
}

fn entry_template<'a>(
    theme: &'a Theme,
    collection_slug: Option<&str>,
    entry_slug: &str,
    saved: &str,
) -> &'a str {
    if !saved.is_empty()
        && let Some(template) = theme.posts.get(saved)
    {
        return template;
    }
    collection_slug
        .and_then(|collection| {
            theme
                .posts
                .get(&format!("{collection}-{entry_slug}"))
                .or_else(|| theme.posts.get(collection))
        })
        .unwrap_or(&theme.post)
}

fn loop_names(template: &str) -> impl Iterator<Item = &str> {
    template
        .split("{{")
        .skip(1)
        .filter_map(|part| part.split_once("}}"))
        .filter_map(|(token, _)| token.trim().strip_prefix("#each "))
        .map(str::trim)
}

fn template_collections<'a>(
    templates: impl Iterator<Item = &'a str> + 'a,
) -> impl Iterator<Item = CollectionQuery> + 'a {
    templates
        .flat_map(loop_names)
        .filter_map(CollectionQuery::parse)
}

pub(super) fn uses_siblings(
    theme: &Theme,
    collection_slug: Option<&str>,
    entry_slug: &str,
    saved_template: &str,
) -> bool {
    [
        entry_template(theme, collection_slug, entry_slug, saved_template),
        &theme.header,
        &theme.footer,
        &theme.page,
    ]
    .into_iter()
    .flat_map(loop_names)
    .any(|name| name == "entries")
}

/// Block types present on the rendered entry. `blocks` fields keep their
/// block array as a JSON string in the entry's `data`; any field value that
/// parses as such an array contributes each block's `type`. Only partials the
/// page can actually render count toward the collection queries — and the
/// one `paginate` loop allowed per page.
pub(super) fn used_block_types(values: &Values) -> std::collections::HashSet<String> {
    values
        .values()
        .filter_map(|raw| serde_json::from_str::<Vec<serde_json::Value>>(raw).ok())
        .flatten()
        .filter_map(|block| {
            block
                .get("type")
                .and_then(|kind| kind.as_str())
                .map(str::to_owned)
        })
        .collect()
}

pub(super) fn referenced_collections(
    theme: &Theme,
    collection_slug: Option<&str>,
    entry_slug: &str,
    saved_template: &str,
    block_types: &std::collections::HashSet<String>,
) -> std::collections::BTreeSet<CollectionQuery> {
    template_collections(
        [
            entry_template(theme, collection_slug, entry_slug, saved_template),
            &theme.header,
            &theme.footer,
            &theme.page,
        ]
        .into_iter()
        .chain(
            theme.blocks.iter().filter_map(|(kind, template)| {
                block_types.contains(kind).then_some(template.as_str())
            }),
        ),
    )
    .collect()
}

/// Collection loops available on the themed 404 page: `404.html` plus the
/// shared header/footer. `paginate`, `related`, `match:`, `matchfield:` and `same:`
/// need a routable entry and page context that a 404 response does not have, so
/// those loops stay empty.
pub(super) fn not_found_collections(theme: &Theme) -> std::collections::BTreeSet<CollectionQuery> {
    template_collections(
        [
            theme.not_found.as_deref().unwrap_or_default(),
            &theme.header,
            &theme.footer,
        ]
        .into_iter(),
    )
    .filter(|query| {
        !query.paginated
            && !query.related
            && query.match_title.is_none()
            && query.match_field.is_none()
            && query.same_field.is_none()
            && query.search_fields.is_empty()
    })
    .collect()
}

#[allow(clippy::too_many_arguments)]
fn fill(
    template: &str,
    vars: &Values,
    fields: &Values,
    html_fields: &std::collections::HashSet<String>,
    entries: &[Entry],
    menus: &Values,
    site: &Values,
    site_html: &std::collections::HashSet<String>,
    plugins: &Values,
) -> String {
    let mut output = String::with_capacity(template.len() + 256);
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let Some(end) = rest[start + 2..].find("}}") else {
            output.push_str(&rest[start..]);
            return output;
        };
        let token = rest[start + 2..start + 2 + end].trim();
        if let Some(name) = token.strip_prefix("#each ") {
            let block_end = rest[start + 2 + end + 2..].find("{{/each}}");
            let (inner, after) = match block_end {
                Some(block_end) => (
                    &rest[start + 2 + end + 2..start + 2 + end + 2 + block_end],
                    &rest[start + 2 + end + 2 + block_end + 9..],
                ),
                None => ("", &rest[start + 2 + end + 2..]),
            };
            let name = name.trim();
            let collection = CollectionQuery::parse(name);
            let plain_fields = std::collections::HashSet::new();
            if name == "entries" || collection.is_some() {
                for entry in entries
                    .iter()
                    .filter(|entry| entry.collection.as_ref() == collection.as_ref())
                {
                    output.push_str(&fill(
                        inner,
                        &entry.vars,
                        &entry.fields,
                        if collection.is_some() {
                            &plain_fields
                        } else {
                            html_fields
                        },
                        &[],
                        menus,
                        site,
                        site_html,
                        plugins,
                    ));
                }
            }
            rest = after;
            continue;
        }
        if token == "/each" {
            rest = &rest[start + 2 + end + 2..];
            continue;
        }
        if let Some(key) = token.strip_prefix("#if ") {
            let key = key.trim();
            let after_open = &rest[start + 2 + end + 2..];
            let mut depth = 1usize;
            let mut else_span = None;
            let mut end_span = None;
            let mut scan = 0usize;
            while end_span.is_none() {
                let Some(open) = after_open[scan..].find("{{").map(|i| scan + i) else {
                    break;
                };
                let Some(close) = after_open[open + 2..].find("}}") else {
                    break;
                };
                let tag = after_open[open + 2..open + 2 + close].trim();
                if tag.starts_with("#if ") {
                    depth += 1;
                } else if tag == "/if" {
                    depth -= 1;
                    if depth == 0 {
                        end_span = Some((open, open + 2 + close + 2));
                    }
                } else if tag == "else" && depth == 1 && else_span.is_none() {
                    else_span = Some((open, open + 2 + close + 2));
                }
                scan = open + 2 + close + 2;
            }
            if let Some((end_start, end_after)) = end_span {
                let (then_html, else_html) = match else_span {
                    Some((else_start, else_end)) => {
                        (&after_open[..else_start], &after_open[else_end..end_start])
                    }
                    None => (&after_open[..end_start], ""),
                };
                let value = fields
                    .get(key)
                    .or_else(|| vars.get(key))
                    .map(String::as_str)
                    .unwrap_or_default()
                    .trim();
                let truthy = !value.is_empty() && !matches!(value, "false" | "0" | "null");
                output.push_str(&fill(
                    if truthy { then_html } else { else_html },
                    vars,
                    fields,
                    html_fields,
                    entries,
                    menus,
                    site,
                    site_html,
                    plugins,
                ));
                rest = &after_open[end_after..];
            } else {
                rest = after_open;
            }
            continue;
        }
        if let Some(id) = token.strip_prefix("form:") {
            output.push_str(&super::plugins::forms::placeholder(id));
        } else if let Some(key) = token.strip_prefix("field:") {
            if let Some((field, layout)) = key.split_once(":srcset:") {
                output.push_str(&preview_srcset(
                    fields.get(field).map_or("", String::as_str),
                    layout,
                ));
                rest = &rest[start + 2 + end + 2..];
                continue;
            }
            // `:text` strips markup first — a field key cannot contain a colon.
            let (key, mode) = match key
                .strip_suffix(":text")
                .map(|key| (key, "text"))
                .or_else(|| key.strip_suffix(":hours").map(|key| (key, "hours")))
                .or_else(|| key.strip_suffix(":open").map(|key| (key, "open")))
            {
                Some((key, mode)) => (key, mode),
                None => (key, ""),
            };
            let value = fields.get(key).map_or("", String::as_str);
            if mode == "text" {
                output.push_str(&web::escape(&plain_text(value)));
            } else if mode == "hours" {
                output.push_str(&opening_hours(value));
            } else if mode == "open" {
                output.push_str(&open_now(value, vars.get("now").map_or("", String::as_str)));
            } else if html_fields.contains(key) {
                output.push_str(value);
            } else {
                output.push_str(&web::escape(value));
            }
        } else if let Some(key) = token.strip_prefix("site:") {
            let value = site.get(key).map_or("", String::as_str);
            if site_html.contains(key) {
                output.push_str(value);
            } else {
                output.push_str(&web::escape(value));
            }
        } else if let Some(key) = token.strip_prefix("plugin:") {
            if let Some(html) = plugins.get(key) {
                output.push_str(html);
            }
        } else if let Some(key) = token.strip_prefix("menu:") {
            if let Some(html) = menus.get(key) {
                output.push_str(html);
            }
        } else if let Some(value) = vars.get(token) {
            output.push_str(value);
        }
        rest = &rest[start + 2 + end + 2..];
    }
    output.push_str(rest);
    output
}

// A width-based srcset replaces the full-size src for supported browsers.
// Leave external URLs alone, including URLs with signatures or query strings.
fn preview_srcset(value: &str, layout: &str) -> String {
    let Some((key, file)) = value
        .strip_prefix("/uploads/")
        .and_then(|path| path.split_once('/'))
    else {
        return String::new();
    };
    if !super::media::valid_key(key) || file.contains('/') || file.is_empty() {
        return String::new();
    }
    let widths: &[u32] = match layout {
        "mini" => &[160],
        "list" => &[384, 640],
        "card" => &[640],
        "profile" => &[640, 1152],
        _ => return String::new(),
    };
    widths
        .iter()
        .map(|width| format!("/uploads/{key}/preview/{width} {width}w"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Opening hours for `{{field:key:hours}}` — imported `day: time` lines become
/// definition-list rows; other lines (OSM rules, notes) render full width.
fn opening_hours(value: &str) -> String {
    let rows = value
        .split(['\n', ';'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(28)
        .map(|line| {
            if let Some((day, hours)) = line.split_once(": ") {
                format!(
                    "<div><dt>{}</dt><dd>{}</dd></div>",
                    web::escape(day.trim_end_matches(':')),
                    web::escape(hours.trim())
                )
            } else {
                format!(
                    r#"<div class="field-hours-note"><dd>{}</dd></div>"#,
                    web::escape(line)
                )
            }
        })
        .collect::<String>();
    if rows.is_empty() {
        String::new()
    } else {
        format!(r#"<dl class="field-hours">{rows}</dl>"#)
    }
}

/// "Nu geopend"/"Gesloten" badge for `{{field:key:open}}` — `now` is the
/// caller's `"weekday|minutes"` marker in the workspace timezone (0 =
/// maandag). Evaluates the imported `day: time` lines; renders nothing when
/// today's schedule cannot be determined (OSM rules, notes, missing day).
fn open_now(value: &str, now: &str) -> String {
    const DAYS: [&str; 7] = [
        "maandag",
        "dinsdag",
        "woensdag",
        "donderdag",
        "vrijdag",
        "zaterdag",
        "zondag",
    ];
    let Some((day, minutes)) = now.split_once('|') else {
        return String::new();
    };
    let (Ok(day), Ok(minutes)) = (day.parse::<usize>(), minutes.parse::<u32>()) else {
        return String::new();
    };
    let Some(today_name) = DAYS.get(day) else {
        return String::new();
    };
    let line = |day: &str| {
        value
            .split(['\n', ';'])
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .find_map(|line| {
                line.split_once(": ").and_then(|(name, hours)| {
                    name.trim_end_matches(':')
                        .trim()
                        .eq_ignore_ascii_case(day)
                        .then(|| hours.trim())
                })
            })
    };
    let clock = |text: &str| -> Option<u32> {
        let text = text.trim();
        let (hour, minute) = text.split_once(':').map_or((text, "0"), |(h, m)| (h, m));
        let (Ok(hour), Ok(minute)) = (hour.trim().parse::<u32>(), minute.trim().parse::<u32>())
        else {
            return None;
        };
        (hour < 24 && minute < 60 || hour == 24 && minute == 0).then(|| hour * 60 + minute)
    };
    let ranges = |hours: &str| -> Vec<(u32, u32)> {
        hours
            .split(',')
            .filter_map(|part| {
                let (start, end) = part.trim().split_once(&['–', '—', '-'][..])?;
                Some((clock(start)?, clock(end)?))
            })
            .collect()
    };
    let open_at = |spans: &[(u32, u32)], t: u32| {
        spans.iter().any(|&(start, end)| {
            if end >= start {
                t >= start && t < end
            } else {
                // After midnight only yesterday's shift can still be open.
                t >= start
            }
        })
    };
    // An overnight range from yesterday may still be running.
    let yesterday_open = DAYS
        .get((day + 6) % 7)
        .and_then(|d| line(d))
        .is_some_and(|hours| {
            ranges(hours)
                .into_iter()
                .any(|(start, end)| start > end && minutes < end)
        });
    let today = line(today_name).unwrap_or_default();
    let lower = today.to_lowercase();
    let closed_day = lower.contains("gesloten") || lower.contains("closed");
    let all_day =
        lower.contains("24 uur") || lower.contains("24 hours") || lower.contains("altijd open");
    let spans = ranges(today);
    let open = yesterday_open || all_day || (!closed_day && open_at(&spans, minutes));
    if !open && !closed_day && spans.is_empty() && !all_day {
        return String::new();
    }
    let (class, label) = if open {
        ("is-open", "Nu geopend")
    } else {
        ("is-closed", "Gesloten")
    };
    let detail = if closed_day || yesterday_open {
        String::new()
    } else {
        format!(" · {}", web::escape(today))
    };
    format!(r#"<span class="open-now {class}">{label}{detail}</span>"#)
}

/// Plain-text content of an HTML fragment for `{{field:key:text}}` — tags are
/// dropped and block boundaries keep a separating space.
fn plain_text(value: &str) -> String {
    if !value.contains('<') {
        return value.to_owned();
    }
    const BLOCK: &[&str] = &[
        "address",
        "article",
        "aside",
        "blockquote",
        "br",
        "dd",
        "details",
        "div",
        "dl",
        "dt",
        "figcaption",
        "figure",
        "footer",
        "form",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "header",
        "hr",
        "li",
        "main",
        "nav",
        "ol",
        "p",
        "pre",
        "section",
        "summary",
        "table",
        "tbody",
        "td",
        "tfoot",
        "th",
        "thead",
        "tr",
        "ul",
    ];
    let mut spaced = value.to_owned();
    for tag in BLOCK {
        spaced = spaced
            .replace(&format!("<{tag}>"), &format!(" <{tag}>"))
            .replace(&format!("<{tag} "), &format!(" <{tag} "))
            .replace(&format!("<{tag}/"), &format!(" <{tag}/"))
            .replace(&format!("</{tag}>"), &format!("</{tag}> "));
    }
    let document = scraper::Html::parse_fragment(&spaced);
    let mut text = String::with_capacity(spaced.len());
    for node in document.root_element().descendants() {
        let Some(chunk) = node.value().as_text() else {
            continue;
        };
        if node.ancestors().any(|ancestor| {
            ancestor.value().as_element().is_some_and(|element| {
                matches!(
                    element.name(),
                    "script" | "style" | "template" | "noscript" | "head" | "title"
                )
            })
        }) {
            continue;
        }
        text.push_str(&chunk.text);
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Render context for `{{#each collection:…}}` loops inside block partials.
pub(super) struct BlockScope<'a> {
    pub(super) entries: &'a [Entry],
    pub(super) menus: &'a Values,
    pub(super) site: &'a Values,
    pub(super) site_html: &'a std::collections::HashSet<String>,
    pub(super) plugins: &'a Values,
    /// Page-level vars (pagination/results tokens) resolvable inside partials.
    pub(super) vars: &'a Values,
}

/// Fills a `block-<type>.html` partial with one block's values. Every token is
/// escaped except `{{html}}`, which holds sanitized rich text. Partials support
/// `{{#each}}` repeaters, `{{#if}}…{{else}}…{{/if}}` conditionals over the
/// block's stored values, `{{#each collection:…}}` loops rendered like
/// template-level collection loops (fields escaped as plain text), and the
/// page's pagination/results vars (`{{pagination_links}}`, `{{results_total}}`,
/// …) — a block field always wins when a name collides.
fn fill_block(
    template: &str,
    block: &serde_json::Map<String, serde_json::Value>,
    scope: &BlockScope<'_>,
) -> String {
    const CLOSE: &str = "{{/each}}";
    let mut output = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let Some(end) = rest[start + 2..].find("}}") else {
            output.push_str(&rest[start..]);
            return output;
        };
        let token = rest[start + 2..start + 2 + end].trim();
        let after = &rest[start + 2 + end + 2..];
        if let Some(key) = token.strip_prefix("#each ") {
            let key = key.trim();
            if let Some(close_at) = after.find(CLOSE) {
                let inner = &after[..close_at];
                if let Some(collection) = CollectionQuery::parse(key) {
                    let plain_fields = std::collections::HashSet::new();
                    for entry in scope
                        .entries
                        .iter()
                        .filter(|entry| entry.collection.as_ref() == Some(&collection))
                    {
                        output.push_str(&fill(
                            inner,
                            &entry.vars,
                            &entry.fields,
                            &plain_fields,
                            &[],
                            scope.menus,
                            scope.site,
                            scope.site_html,
                            scope.plugins,
                        ));
                    }
                } else if let Some(items) = block.get(key).and_then(|value| value.as_array()) {
                    for item in items {
                        if let Some(object) = item.as_object() {
                            output.push_str(&fill_block(inner, object, scope));
                        }
                    }
                }
                rest = &after[close_at + CLOSE.len()..];
            } else {
                rest = after;
            }
            continue;
        }
        if let Some(key) = token.strip_prefix("#if ") {
            let mut depth = 1usize;
            let mut else_span = None;
            let mut end_span = None;
            let mut scan = 0usize;
            while end_span.is_none() {
                let Some(open) = after[scan..].find("{{").map(|i| scan + i) else {
                    break;
                };
                let Some(close) = after[open + 2..].find("}}") else {
                    break;
                };
                let tag = after[open + 2..open + 2 + close].trim();
                if tag.starts_with("#if ") {
                    depth += 1;
                } else if tag == "/if" {
                    depth -= 1;
                    if depth == 0 {
                        end_span = Some((open, open + 2 + close + 2));
                    }
                } else if tag == "else" && depth == 1 && else_span.is_none() {
                    else_span = Some((open, open + 2 + close + 2));
                }
                scan = open + 2 + close + 2;
            }
            if let Some((end_start, end_after)) = end_span {
                let (then_html, else_html) = match else_span {
                    Some((else_start, else_end)) => {
                        (&after[..else_start], &after[else_end..end_start])
                    }
                    None => (&after[..end_start], ""),
                };
                let truthy = if block.contains_key(key.trim()) {
                    block_truthy(block, key.trim())
                } else {
                    scope.vars.get(key.trim()).is_some_and(|value| {
                        let value = value.trim();
                        !value.is_empty() && !matches!(value, "false" | "0" | "null")
                    })
                };
                output.push_str(&fill_block(
                    if truthy { then_html } else { else_html },
                    block,
                    scope,
                ));
                rest = &after[end_after..];
            } else {
                rest = after;
            }
            continue;
        }
        if let Some(id) = token.strip_prefix("form:") {
            let id = block.get(id).and_then(|v| v.as_str()).unwrap_or(id);
            output.push_str(&super::plugins::forms::placeholder(id));
            rest = after;
            continue;
        }
        if let Some((field, layout)) = token.split_once(":srcset:") {
            if let Some(value) = block.get(field).and_then(|v| v.as_str()) {
                output.push_str(&preview_srcset(value, layout));
            }
            rest = after;
            continue;
        }
        let (key, raw) = match token.split_once(':') {
            Some((key, "raw")) => (key.trim(), true),
            _ => (token, token == "html"),
        };
        if let Some(value) = block.get(key).and_then(|value| value.as_str()) {
            if raw {
                output.push_str(value);
            } else {
                output.push_str(&web::escape(value));
            }
        } else if let Some(value) = scope.vars.get(key) {
            // Page vars (e.g. pagination_links) are already escaped or built HTML.
            output.push_str(value);
        }
        rest = after;
    }
    output.push_str(rest);
    output
}

/// Whether a stored block value counts as truthy for `{{#if key}}`.
fn block_truthy(block: &serde_json::Map<String, serde_json::Value>, key: &str) -> bool {
    match block.get(key) {
        Some(serde_json::Value::String(value)) => {
            let value = value.trim();
            !value.is_empty() && !matches!(value, "false" | "0" | "null")
        }
        Some(serde_json::Value::Bool(value)) => *value,
        Some(serde_json::Value::Number(value)) => value.as_f64().is_some_and(|n| n != 0.0),
        Some(serde_json::Value::Array(items)) => !items.is_empty(),
        _ => false,
    }
}

/// Built-in HTML for a block when the theme has no `block-<type>.html` partial.
fn default_block(block: &serde_json::Map<String, serde_json::Value>) -> String {
    let text = |key: &str| {
        block
            .get(key)
            .and_then(|value| value.as_str())
            .unwrap_or_default()
    };
    match text("type") {
        "heading" => {
            let level = match text("level") {
                "h3" => "h3",
                "h4" => "h4",
                _ => "h2",
            };
            format!("<{level}>{}</{level}>", web::escape(text("text")))
        }
        "text" => text("html").to_owned(),
        "image" => {
            let url = text("url");
            if url.is_empty() {
                return String::new();
            }
            let caption = text("caption");
            let caption = if caption.is_empty() {
                String::new()
            } else {
                format!("<figcaption>{}</figcaption>", web::escape(caption))
            };
            format!(
                r#"<figure class="block-image"><img src="{}" alt="{}">{caption}</figure>"#,
                web::escape(url),
                web::escape(text("alt"))
            )
        }
        "quote" => {
            let cite = text("cite");
            let cite = if cite.is_empty() {
                String::new()
            } else {
                format!("<cite>{}</cite>", web::escape(cite))
            };
            format!(
                "<blockquote><p>{}</p>{cite}</blockquote>",
                web::escape(text("text"))
            )
        }
        "button" => {
            let url = text("url");
            if url.is_empty() {
                return String::new();
            }
            format!(
                r#"<p class="block-button"><a href="{}">{}</a></p>"#,
                web::escape(url),
                web::escape(text("label"))
            )
        }
        "divider" => "<hr>".into(),
        "form" => super::plugins::forms::placeholder(text("form_id")),
        _ => String::new(),
    }
}

/// Renders a `blocks` field's stored JSON array to HTML for `{{field:key}}`.
/// Each block uses the theme's `block-<type>.html` partial, or a built-in
/// default when the theme does not define one.
pub(super) fn render_blocks(
    data: &str,
    templates: &HashMap<String, String>,
    scope: &BlockScope<'_>,
) -> String {
    let Ok(blocks) = serde_json::from_str::<Vec<serde_json::Map<String, serde_json::Value>>>(data)
    else {
        return String::new();
    };
    blocks
        .iter()
        .map(
            |block| match block.get("type").and_then(|kind| kind.as_str()) {
                Some(kind) => templates
                    .get(kind)
                    .map(|template| fill_block(template, block, scope))
                    .unwrap_or_else(|| default_block(block)),
                None => String::new(),
            },
        )
        .collect()
}

/// Renders the optional `404.html` part like a page, without entry fields.
pub(super) fn render_not_found(
    theme: &Theme,
    vars: &Values,
    entries: &[Entry],
    menus: &Values,
    site: &Values,
    site_html: &std::collections::HashSet<String>,
    plugins: &Values,
) -> Option<String> {
    let template = theme.not_found.as_deref()?;
    let fields = Values::new();
    let html_fields = std::collections::HashSet::new();
    let header = fill(
        &theme.header,
        vars,
        &fields,
        &html_fields,
        entries,
        menus,
        site,
        site_html,
        plugins,
    );
    let footer = fill(
        &theme.footer,
        vars,
        &fields,
        &html_fields,
        entries,
        menus,
        site,
        site_html,
        plugins,
    );
    let mut page_vars = vars.clone();
    page_vars.insert("content".into(), String::new());
    page_vars.insert("header".into(), header);
    page_vars.insert("footer".into(), footer);
    page_vars.insert(
        "stylesheet".into(),
        if theme.has_css {
            format!(
                r#"<link rel="stylesheet" href="/themes/{}/style.css">"#,
                web::escape(&theme.slug)
            )
        } else {
            String::new()
        },
    );
    Some(fill(
        template,
        &page_vars,
        &fields,
        &html_fields,
        entries,
        menus,
        site,
        site_html,
        plugins,
    ))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_entry(
    theme: &Theme,
    collection_slug: Option<&str>,
    entry_slug: &str,
    saved_template: &str,
    vars: &Values,
    content: &str,
    fields: &Values,
    html_fields: &std::collections::HashSet<String>,
    entries: &[Entry],
    menus: &Values,
    site: &Values,
    site_html: &std::collections::HashSet<String>,
    plugins: &Values,
) -> String {
    let post = entry_template(theme, collection_slug, entry_slug, saved_template);
    let mut post_vars = vars.clone();
    post_vars.insert("content".into(), content.to_owned());
    let article = fill(
        post,
        &post_vars,
        fields,
        html_fields,
        entries,
        menus,
        site,
        site_html,
        plugins,
    );
    let header = fill(
        &theme.header,
        vars,
        fields,
        html_fields,
        entries,
        menus,
        site,
        site_html,
        plugins,
    );
    let footer = fill(
        &theme.footer,
        vars,
        fields,
        html_fields,
        entries,
        menus,
        site,
        site_html,
        plugins,
    );
    let mut page_vars = vars.clone();
    page_vars.insert("content".into(), article);
    page_vars.insert("header".into(), header);
    page_vars.insert("footer".into(), footer);
    page_vars.insert(
        "stylesheet".into(),
        if theme.has_css {
            format!(
                r#"<link rel="stylesheet" href="/themes/{}/style.css">"#,
                web::escape(&theme.slug)
            )
        } else {
            String::new()
        },
    );
    fill(
        &theme.page,
        &page_vars,
        fields,
        html_fields,
        entries,
        menus,
        site,
        site_html,
        plugins,
    )
}

async fn stylesheet(Path(slug): Path<String>) -> Response {
    match read_part(&slug, "style.css") {
        Some(css) if !css.is_empty() => (
            [
                (header::CONTENT_TYPE, "text/css; charset=utf-8"),
                (header::CACHE_CONTROL, "public, max-age=60"),
            ],
            css,
        )
            .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Public theme assets under `themes/{slug}/assets/`, e.g.
/// `/themes/almeredirect/assets/icons/Menu01Icon.svg`. Dotfiles and `..`
/// segments are rejected and the resolved file must stay inside `assets/`.
async fn theme_asset(Path((slug, path)): Path<(String, String)>) -> Response {
    if !valid_slug(&slug)
        || path.starts_with('/')
        || path.contains('\\')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == ".." || part.starts_with('.'))
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let root = theme_dir(&slug).join("assets");
    let Ok(root) = root.canonicalize() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let file = match root.join(&path).canonicalize() {
        Ok(file) if file.starts_with(&root) && file.is_file() => file,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let Ok(bytes) = std::fs::read(&file) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let kind = match file
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("ico") => "image/x-icon",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("pdf") => "application/pdf",
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("json") => "application/json",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    };
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "public, max-age=60"),
        ],
        bytes,
    )
        .into_response()
}

pub(super) struct Context {
    pub(super) user: User,
    pub(super) workspace_id: u64,
}

pub(super) async fn context(state: &AppState, headers: &HeaderMap) -> Result<Context, Response> {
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
    })
}

pub(super) fn failure(status: StatusCode, message: &str) -> Response {
    (status, Html(web::document("Themes", "workspace-page", &format!(
        r#"<main><section class="card w-full"><h1>Themes</h1><p class="message error" role="alert">{}</p><p><a href="/ord-manage/themes">Back to themes</a></p></section></main>"#, web::escape(message)
    )))).into_response()
}

pub(super) fn value<'a>(values: &'a Values, key: &str) -> &'a str {
    values.get(key).map(String::as_str).unwrap_or_default()
}

pub(super) fn verify(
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

pub(super) fn hidden(state: &AppState, headers: &HeaderMap, ctx: &Context) -> String {
    let token = web::csrf_token(headers, state.secure_cookies);
    format!(
        r#"<input type="hidden" name="csrf" value="{token}"><input type="hidden" name="workspace_id" value="{}">"#,
        ctx.workspace_id
    )
}

pub(super) async fn page(
    state: &AppState,
    headers: &HeaderMap,
    ctx: &Context,
    title: &str,
    body: &str,
    status: StatusCode,
) -> Response {
    let token = web::csrf_token(headers, state.secure_cookies);
    let content = web::workspace_content(state, &ctx.user, &token, "Themes", body).await;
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

pub(super) fn database<T>(result: Result<T, sqlx::Error>) -> Result<T, Response> {
    result.map_err(|_| {
        failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not save or load settings. Please try again.",
        )
    })
}

async fn list(State(state): State<AppState>, headers: HeaderMap) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let active: Option<String> = database(
        sqlx::query_scalar(&crate::db::sql("SELECT theme FROM workspaces WHERE id = ?"))
            .bind(ctx.workspace_id)
            .fetch_one(&state.pool)
            .await,
    )?;
    let mut cards = String::new();
    for (slug, name) in installed() {
        let slug_escaped = web::escape(&slug);
        let name = web::escape(&name);
        let active_badge = if active.as_deref() == Some(slug.as_str()) {
            r#"<span class="workspace-active-label">Active</span>"#
        } else {
            ""
        };
        cards.push_str(&format!(r#"<a class="card site-card" href="/ord-manage/themes/{slug_escaped}"><span class="workspace-avatar">T</span><div class="min-w-0"><h2>{name}</h2><p>{slug_escaped}</p></div>{active_badge}<span class="site-open">Open →</span></a>"#));
    }
    if cards.is_empty() {
        cards = "<section class=\"card\"><h2>No themes installed</h2><p>Add a folder to the <code>themes/</code> directory with <code>page.html</code>, <code>post.html</code>, and optional <code>header.html</code>, <code>footer.html</code>, and <code>style.css</code> files.</p></section>".into();
    }
    let note = if active.is_none() {
        "<p class=\"field-hint mt-4\">No theme is active. Public pages use the built-in layout until you activate one.</p>"
    } else {
        ""
    };
    let path = web::escape(&dir().display().to_string());
    let body = format!(
        r#"<section class="dashboard"><div class="dashboard-heading"><div><p class="eyebrow">DESIGN</p><h1>Themes</h1><p class="intro">Themes are folders in <code>{path}</code>. Copy the <code>classic</code> theme to create your own.</p></div><a class="site-action" href="/ord-manage/customizer">Customizer</a></div><div class="grid gap-4">{cards}</div>{note}</section>"#
    );
    Ok(page(&state, &headers, &ctx, "Themes", &body, StatusCode::OK).await)
}

async fn show(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(query): Query<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let Some(theme) = load_theme(&slug) else {
        return Err(failure(StatusCode::NOT_FOUND, "Theme not found."));
    };
    let active: Option<String> = database(
        sqlx::query_scalar(&crate::db::sql("SELECT theme FROM workspaces WHERE id = ?"))
            .bind(ctx.workspace_id)
            .fetch_one(&state.pool)
            .await,
    )?;
    let name = web::escape(&theme.name);
    let slug_escaped = web::escape(&slug);
    let hidden = hidden(&state, &headers, &ctx);
    let is_active = active.as_deref() == Some(slug.as_str());
    let activate = if is_active {
        format!(
            r#"<form method="post" action="/ord-manage/themes/{slug_escaped}/activate">{hidden}<input type="hidden" name="theme" value=""><button class="secondary" type="submit">Deactivate</button></form>"#
        )
    } else {
        format!(
            r#"<form method="post" action="/ord-manage/themes/{slug_escaped}/activate">{hidden}<input type="hidden" name="theme" value="{slug_escaped}"><button class="site-action" type="submit">Activate theme</button></form>"#
        )
    };
    let badge = if is_active {
        r#" <span class="workspace-active-label">Active</span>"#
    } else {
        ""
    };
    let notice = if value(&query, "renamed") == "1" {
        r#"<p class="message success" role="status">Theme renamed.</p>"#
    } else {
        ""
    };
    let collections = database(
        sqlx::query(&crate::db::sql(
            "SELECT name FROM content_types WHERE theme = ? AND workspace_id = ? ORDER BY name",
        ))
        .bind(&slug)
        .bind(ctx.workspace_id)
        .fetch_all(&state.pool)
        .await,
    )?;
    let used_by = if collections.is_empty() {
        String::new()
    } else {
        let names = collections
            .iter()
            .map(|row| web::escape(row.get::<&str, _>("name")))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "<p class=\"field-hint mt-4\">Collections using this theme for all entries: {names}</p>"
        )
    };
    let mut files = String::new();
    for (_, file) in PARTS {
        let present = read_part(&slug, file).is_some();
        files.push_str(&format!(
            r#"<li class="content-field-row"><code>{file}</code><span class="theme-file-status{}">{}</span></li>"#,
            if present { " installed" } else { "" },
            if present { "Installed" } else { "Missing" }
        ));
    }
    let mut collection_posts: Vec<&String> = theme.posts.keys().collect();
    collection_posts.sort();
    for collection in collection_posts {
        let file = format!("post-{collection}.html");
        files.push_str(&format!(
            r#"<li class="content-field-row"><code>{file}</code><span class="theme-file-status installed">Installed</span></li>"#
        ));
    }
    let mut block_partials: Vec<&String> = theme.blocks.keys().collect();
    block_partials.sort();
    for block in block_partials {
        let file = format!("blocks/{block}.html");
        files.push_str(&format!(
            r#"<li class="content-field-row"><code>{file}</code><span class="theme-file-status installed">Installed</span></li>"#
        ));
    }
    let path = web::escape(&theme_dir(&slug).display().to_string());
    let body = format!(
        r#"<section class="dashboard menu-overview">
<div class="menu-overview-heading"><div><p class="eyebrow">THEME</p><h1>{name}{badge}</h1><p class="menu-overview-description"><code>{path}</code></p></div><div class="menu-overview-actions"><a class="collection-secondary-action" href="/ord-manage/customizer">Customizer</a>{activate}</div></div>{notice}
<div class="menu-overview-layout"><div class="menu-editor-main"><section class="card"><h2>Files</h2><ul class="content-fields">{files}</ul><p class="field-hint mt-4">Edit these files on disk to change the theme. Use <code>post-collection-slug.html</code> to give one collection its own entry template, or <code>post-collection-slug-entry-slug.html</code> for a single entry; <code>post.html</code> remains the fallback. Use <code>block-text.html</code>, <code>block-heading.html</code>, <code>block-image.html</code>, <code>block-quote.html</code>, <code>block-button.html</code>, or <code>block-divider.html</code> to style each Content blocks type; their values fill <code>{{{{type}}}}</code>, <code>{{{{text}}}}</code>, <code>{{{{html}}}}</code>, <code>{{{{url}}}}</code>, <code>{{{{alt}}}}</code>, <code>{{{{caption}}}}</code>, <code>{{{{cite}}}}</code>, <code>{{{{label}}}}</code>, and <code>{{{{level}}}}</code>. A field's custom block types render with <code>blocks/&lt;your-slug&gt;.html</code> (or the flat <code>block-&lt;slug&gt;.html</code>); its fields fill <code>{{{{key}}}}</code> tokens (<code>{{{{key:raw}}}}</code> renders a value unescaped, for sanitized rich text) and repeater fields loop with <code>{{{{#each key}}}}…{{{{/each}}}}</code>. Templates support <code>{{{{title}}}}</code>, <code>{{{{site_title}}}}</code>, <code>{{{{content}}}}</code>, <code>{{{{header}}}}</code>, <code>{{{{footer}}}}</code>, <code>{{{{stylesheet}}}}</code>, <code>{{{{language}}}}</code>, <code>{{{{slug}}}}</code>, <code>{{{{url}}}}</code>, <code>{{{{domain}}}}</code>, <code>{{{{robots}}}}</code>, <code>{{{{date}}}}</code> (the entry's creation date in the site's date format), and <code>{{{{field:key}}}}</code>. Render menus with <code>{{{{menu:slug}}}}</code>, loop sibling published entries with <code>{{{{#each entries}}}}…{{{{/each}}}}</code>, or a collection with <code>{{{{#each collection:slug}}}}…{{{{/each}}}}</code>. Add <code>sort:title</code>, <code>limit:3</code>, <code>skip:N</code>, or <code>where:key</code> inside the opening tag to sort, shorten, offset, or only list entries whose <code>key</code> field has a value (a checked checkbox counts; empty, <code>false</code>, and <code>0</code> do not). Use <code>where:!key</code> for the opposite — only entries where <code>key</code> is empty or unchecked. Add <code>hidden</code> to also list entries whose permalink is hidden (their public page stays unavailable). Show markup only when a field or value is truthy with <code>{{{{#if key}}}}…{{{{/if}}}}</code>, with an optional <code>{{{{else}}}}…{{{{/if}}}}</code> branch — for example a sponsored or external-URL card variant. Rich text fields render their saved HTML through <code>{{{{field:key}}}}</code>. Add <code>:text</code> — <code>{{{{field:key:text}}}}</code> — to strip markup and render only the text content, for description fields that contain stored HTML. Add <code>:hours</code> — <code>{{{{field:key:hours}}}}</code> — to render stored opening hours as a styled day/time list (<code>.field-hours</code>), and <code>:open</code> — <code>{{{{field:key:open}}}}</code> — to render a “Nu geopend”/“Gesloten” badge (<code>.open-now</code>) when the stored day/time lines can be evaluated against the current time. Site values from the <a href="/ord-manage/customizer">Customizer</a> render with <code>{{{{site:key}}}}</code>, such as <code>{{{{site:logo}}}}</code>.</p>{used_by}</section></div>
<aside class="card menu-overview-theme" aria-labelledby="theme-rename-heading"><span class="menu-overview-theme-icon" aria-hidden="true"><svg viewBox="0 0 24 24"><path d="m16 3 5 5-12 12-6 1 1-6Z"/><path d="m14 5 5 5"/></svg></span><h2 id="theme-rename-heading">Rename theme</h2><p>Shown in the theme list. Saved as the “Theme Name” header in <code>style.css</code>.</p><form method="post" action="/ord-manage/themes/{slug_escaped}/rename">{hidden}<label for="theme-name">Name</label><input id="theme-name" name="name" value="{name}" maxlength="80" required><button class="site-action mt-4" type="submit">Rename theme</button></form></aside></div></section>"#
    );
    Ok(page(&state, &headers, &ctx, "Theme", &body, StatusCode::OK).await)
}

async fn rename(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    if load_theme(&slug).is_none() {
        return Err(failure(StatusCode::NOT_FOUND, "Theme not found."));
    }
    let name = value(&values, "name").trim();
    if name.is_empty()
        || name.chars().count() > 80
        || name.chars().any(|c| c.is_control() || c == '<')
        || name.contains("*/")
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Use a theme name of 1–80 characters without < or */.",
        ));
    }
    let css = read_part(&slug, "style.css").unwrap_or_default();
    let mut renamed = false;
    let mut next = String::new();
    for (index, line) in css.lines().enumerate() {
        if index < 20 && !renamed && line.trim().starts_with("Theme Name:") {
            renamed = true;
            next.push_str("Theme Name: ");
            next.push_str(name);
        } else {
            next.push_str(line);
        }
        next.push('\n');
    }
    if !renamed {
        next = format!("/*\nTheme Name: {name}\n*/\n{next}");
    }
    std::fs::write(theme_dir(&slug).join("style.css"), next).map_err(|_| {
        failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not update the theme name.",
        )
    })?;
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/themes/{slug}?renamed=1"),
    ))
}

async fn activate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let theme: Option<String> = match value(&values, "theme") {
        "" => None,
        selected if selected == slug => Some(slug.clone()),
        _ => {
            return Err(failure(StatusCode::BAD_REQUEST, "Invalid theme selection."));
        }
    };
    if theme.is_some() && load_theme(&slug).is_none() {
        return Err(failure(StatusCode::NOT_FOUND, "Theme not found."));
    }
    database(
        sqlx::query(&crate::db::sql(
            "UPDATE workspaces SET theme = ? WHERE id = ? AND owner_id = ?",
        ))
        .bind(theme)
        .bind(ctx.workspace_id)
        .bind(ctx.user.id)
        .execute(&state.pool)
        .await,
    )?;
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/themes/{slug}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_classic_renders_a_page() {
        let theme = load_theme("classic").expect("Classic theme");
        let vars = Values::from([
            ("title".into(), "Sample".into()),
            ("url".into(), "/sample".into()),
            ("site_title".into(), "Demo".into()),
            ("slug".into(), "sample".into()),
            ("language".into(), "en".into()),
        ]);
        let html = render_entry(
            &theme,
            None,
            "entry",
            "",
            &vars,
            "<p>Example content</p>",
            &Values::new(),
            &Default::default(),
            &[],
            &Values::new(),
            &Values::new(),
            &Default::default(),
            &Values::new(),
        );
        assert!(html.contains("/themes/classic/style.css"));
        assert!(html.contains("<p>Example content</p>"));
        assert!(!html.contains("{{"));
    }

    #[test]
    fn field_text_modifier_strips_markup() {
        let fields = Values::from([(
            "intro".into(),
            "<p><span>Hello <b>world</b>.</span></p><p>Second &amp; more</p>".into(),
        )]);
        let html = fill(
            "<p>{{field:intro:text}}</p><p>{{field:intro}}</p>",
            &Values::new(),
            &fields,
            &Default::default(),
            &[],
            &Values::new(),
            &Values::new(),
            &Default::default(),
            &Values::new(),
        );
        assert!(html.contains("<p>Hello world. Second &amp; more</p>"));
        assert!(html.contains("&lt;p&gt;&lt;span&gt;Hello"));
    }

    #[test]
    fn field_hours_modifier_renders_day_rows_and_keeps_notes_and_osm_lines() {
        let fields = Values::from([(
            "openingstijden".into(),
            "maandag: Gesloten\ndinsdag: 09:00–18:00\nvrijdag: 09:00–18:00 (Tijdens Nieuwjaarsdag afwijkend)\nMo-Fr 09:00-18:00; <b>bold</b>".into(),
        )]);
        let html = fill(
            "{{field:openingstijden:hours}}",
            &Values::new(),
            &fields,
            &Default::default(),
            &[],
            &Values::new(),
            &Values::new(),
            &Default::default(),
            &Values::new(),
        );
        assert!(html.contains(r#"<dl class="field-hours">"#));
        assert!(html.contains("<div><dt>maandag</dt><dd>Gesloten</dd></div>"));
        assert!(html.contains("<div><dt>dinsdag</dt><dd>09:00–18:00</dd></div>"));
        // A colon inside the hours never splits the row.
        assert!(html.contains(
            "<div><dt>vrijdag</dt><dd>09:00–18:00 (Tijdens Nieuwjaarsdag afwijkend)</dd></div>"
        ));
        // OSM-style rules and other lines render as full-width note rows.
        assert!(html.contains(r#"field-hours-note"><dd>Mo-Fr 09:00-18:00</dd>"#));
        assert!(html.contains("&lt;b&gt;bold&lt;/b&gt;"));
        assert!(!html.contains("<b>"));
        let empty = fill(
            "x{{field:openingstijden:hours}}x",
            &Values::new(),
            &Values::new(),
            &Default::default(),
            &[],
            &Values::new(),
            &Values::new(),
            &Default::default(),
            &Values::new(),
        );
        assert_eq!(empty, "xx");
    }

    #[test]
    fn field_open_modifier_marks_now_open_or_closed_only_when_determinable() {
        let fields = Values::from([(
            "openingstijden".into(),
            "maandag: 09:00–18:00\ndinsdag: gesloten\nwoensdag: 10:00–14:00, 17:00–22:00\nvrijdag: 22:00–02:00\nzaterdag: 10:00–14:00\nzondag: 24 uur geopend".into(),
        )]);
        let at = |now: &str| {
            fill(
                "{{field:openingstijden:open}}",
                &Values::from([("now".into(), now.to_owned())]),
                &fields,
                &Default::default(),
                &[],
                &Values::new(),
                &Values::new(),
                &Default::default(),
                &Values::new(),
            )
        };
        // Monday 10:00 inside 09:00–18:00 → open with today's hours.
        assert_eq!(
            at("0|600"),
            r#"<span class="open-now is-open">Nu geopend · 09:00–18:00</span>"#
        );
        // Monday 18:30 outside the range → closed with today's hours.
        assert_eq!(
            at("0|1110"),
            r#"<span class="open-now is-closed">Gesloten · 09:00–18:00</span>"#
        );
        // Tuesday is a closed day — label only.
        assert_eq!(
            at("1|600"),
            r#"<span class="open-now is-closed">Gesloten</span>"#
        );
        // Wednesday 15:00 falls in the lunch break of a split day.
        assert_eq!(
            at("2|900"),
            r#"<span class="open-now is-closed">Gesloten · 10:00–14:00, 17:00–22:00</span>"#
        );
        assert_eq!(
            at("2|1200"),
            r#"<span class="open-now is-open">Nu geopend · 10:00–14:00, 17:00–22:00</span>"#
        );
        assert!(at("4|90").contains("is-closed"));
        assert!(open_now("vrijdag: 22:00–02:00", "5|60").contains("is-open"));
        assert!(open_now("maandag: 09:00-24:00", "0|1439").contains("is-open"));
        assert!(open_now("vrijdag: Gesloten (Nieuwjaarsdag)", "4|900").contains("is-closed"));
        // Saturday 01:30 is still inside Friday's overnight 22–02 range.
        assert_eq!(
            at("5|90"),
            r#"<span class="open-now is-open">Nu geopend</span>"#
        );
        // Saturday 15:00 is outside its own range → closed.
        assert_eq!(
            at("5|900"),
            r#"<span class="open-now is-closed">Gesloten · 10:00–14:00</span>"#
        );
        // Sunday is open 24 hours.
        assert_eq!(
            at("6|600"),
            r#"<span class="open-now is-open">Nu geopend · 24 uur geopend</span>"#
        );
        // Thursday has no line → no badge.
        assert_eq!(at("3|600"), "");
        // A bad marker renders nothing.
        assert_eq!(at(""), "");
        // Unparseable schedules (OSM rules, notes) stay silent.
        let osm = Values::from([("openingstijden".into(), "Mo-Fr 09:00-18:00".into())]);
        assert_eq!(
            fill(
                "{{field:openingstijden:open}}",
                &Values::from([("now".into(), "0|600".to_owned())]),
                &osm,
                &Default::default(),
                &[],
                &Values::new(),
                &Values::new(),
                &Default::default(),
                &Values::new(),
            ),
            ""
        );
    }

    #[test]
    fn fills_template_tokens_and_escapes_fields() {
        let theme = Theme {
            slug: "my-theme".into(),
            name: "My theme".into(),
            page: "<html>{{stylesheet}}<body>{{header}}{{content}}{{footer}}</body></html>".into(),
            post: "<article><h1>{{title}}</h1>{{content}}<p>{{field:intro}}</p></article>".into(),
            posts: HashMap::new(),
            blocks: HashMap::new(),
            header: "<header>{{site_title}}<img src=\"{{site:logo}}\">{{site:missing}}</header>"
                .into(),
            footer: "<footer>f</footer>".into(),
            has_css: true,
            not_found: Some(
                "<html>{{stylesheet}}<body>{{header}}<h1>{{title}}</h1>{{footer}}</body></html>"
                    .into(),
            ),
        };
        let vars = Values::from([
            ("title".into(), web::escape("A <b>post</b>")),
            ("site_title".into(), "Site".into()),
            ("language".into(), "en".into()),
        ]);
        let fields = Values::from([("intro".into(), "Hi <script>".into())]);
        let site = Values::from([("logo".into(), "/uploads/k/logo.png".into())]);
        let html = render_entry(
            &theme,
            None,
            "entry",
            "",
            &vars,
            "<dl>fields</dl>",
            &fields,
            &Default::default(),
            &[],
            &Values::new(),
            &site,
            &Default::default(),
            &Values::new(),
        );
        assert!(html.contains("<header>Site<img src=\"/uploads/k/logo.png\"></header>"));
        assert!(html.contains("<footer>f</footer>"));
        assert!(html.contains("/themes/my-theme/style.css"));
        assert!(html.contains("<h1>A &lt;b&gt;post&lt;/b&gt;</h1>"));
        assert!(html.contains("<p>Hi &lt;script&gt;</p>"));
        assert!(!html.contains("{{"));
        let no_css = Theme {
            has_css: false,
            ..theme
        };
        assert!(
            !render_entry(
                &no_css,
                None,
                "entry",
                "",
                &vars,
                "",
                &fields,
                &Default::default(),
                &[],
                &Values::new(),
                &site,
                &Default::default(),
                &Values::new()
            )
            .contains("style.css")
        );
    }

    #[test]
    fn local_media_srcsets_use_bounded_widths_and_skip_external_urls() {
        let key = "a".repeat(64);
        let path = format!("/uploads/{key}/photo.jpg");
        assert_eq!(
            preview_srcset(&path, "list"),
            format!("/uploads/{key}/preview/384 384w, /uploads/{key}/preview/640 640w")
        );
        assert!(preview_srcset(&path, "profile").contains("1152w"));
        assert_eq!(
            preview_srcset(&path, "mini"),
            format!("/uploads/{key}/preview/160 160w")
        );
        assert!(preview_srcset("https://example.com/image.jpg?size=400", "list").is_empty());
        assert!(preview_srcset("/uploads/invalid/photo.jpg", "list").is_empty());
        let html = fill(
            r#"<img src="{{field:foto}}" srcset="{{field:foto:srcset:card}}">"#,
            &Values::new(),
            &Values::from([("foto".into(), path.clone())]),
            &Default::default(),
            &[],
            &Values::new(),
            &Values::new(),
            &Default::default(),
            &Values::new(),
        );
        assert_eq!(
            html,
            format!(r#"<img src="{path}" srcset="/uploads/{key}/preview/640 640w">"#)
        );
    }

    #[test]
    fn each_entries_iterates_sibling_entries() {
        let theme = Theme {
            slug: "t".into(),
            name: "T".into(),
            page: "{{content}}".into(),
            post: "{{content}}<ul>{{#each entries}}<li><a href=\"{{url}}\">{{title}}</a> {{field:intro}}{{site:tagline}}</li>{{/each}}</ul>".into(),
            posts: HashMap::new(),
            blocks: HashMap::new(),
            header: String::new(),
            footer: String::new(),
            has_css: false,
            not_found: None,
        };
        let entries = vec![
            Entry {
                vars: Values::from([
                    ("title".into(), web::escape("First & <b>")),
                    ("slug".into(), "first".into()),
                    ("url".into(), "/blog/first".into()),
                ]),
                fields: Values::from([("intro".into(), "Hi <em>".into())]),
                collection: None,
            },
            Entry {
                vars: Values::from([
                    ("title".into(), "Second".into()),
                    ("slug".into(), "second".into()),
                    ("url".into(), "/blog/second".into()),
                ]),
                fields: Values::new(),
                collection: None,
            },
        ];
        let html = render_entry(
            &theme,
            None,
            "entry",
            "",
            &Values::new(),
            "BODY",
            &Values::new(),
            &Default::default(),
            &entries,
            &Values::new(),
            &Values::from([("tagline".into(), "T<em>".into())]),
            &Default::default(),
            &Values::new(),
        );
        assert!(html.contains("T&lt;em&gt;"));
        assert!(html.contains(
            r#"<li><a href="/blog/first">First &amp; &lt;b&gt;</a> Hi &lt;em&gt;T&lt;em&gt;</li>"#
        ));
        assert!(html.contains(r#"<li><a href="/blog/second">Second</a> T&lt;em&gt;</li>"#));
        assert!(!html.contains("{{#each"));
        assert!(!html.contains("{{/each}}"));
    }

    #[test]
    fn if_renders_truthy_and_else_branches() {
        let theme = Theme {
            slug: "t".into(),
            name: "T".into(),
            page: "{{content}}".into(),
            post: "{{#each entries}}<p>{{title}}{{#if sponsored}}<b>ad {{field:sponsor_name}}</b>{{else}}{{#if external}}ext{{else}}post{{/if}}{{/if}}</p>{{/each}}".into(),
            posts: HashMap::new(),
            blocks: HashMap::new(),
            header: String::new(),
            footer: String::new(),
            has_css: false,
            not_found: None,
        };
        let entry = |title: &str, fields: Values| Entry {
            vars: Values::from([("title".into(), title.into())]),
            fields,
            collection: None,
        };
        let html = render_entry(
            &theme,
            None,
            "entry",
            "",
            &Values::new(),
            "BODY",
            &Values::new(),
            &Default::default(),
            &[
                entry(
                    "Ad",
                    Values::from([
                        ("sponsored".into(), "true".into()),
                        ("sponsor_name".into(), "Acme".into()),
                    ]),
                ),
                entry("Ext", Values::from([("external".into(), "1".into())])),
                entry("Off", Values::from([("sponsored".into(), "false".into())])),
                entry("Plain", Values::new()),
            ],
            &Values::new(),
            &Values::new(),
            &Default::default(),
            &Values::new(),
        );
        assert!(html.contains("<p>Ad<b>ad Acme</b></p>"));
        assert!(html.contains("<p>Extext</p>"));
        assert!(html.contains("<p>Offpost</p>"));
        assert!(html.contains("<p>Plainpost</p>"));
        assert!(!html.contains("{{#if"));
        assert!(!html.contains("{{/if}}"));
    }

    #[test]
    fn collection_loops_are_isolated_and_escape_fields() {
        let entries = vec![
            Entry {
                vars: Values::from([("title".into(), "Home".into())]),
                fields: Values::new(),
                collection: None,
            },
            Entry {
                vars: Values::from([
                    ("title".into(), "Food &amp; drink".into()),
                    ("url".into(), "/categories/food".into()),
                ]),
                fields: Values::from([("description".into(), "<script>".into())]),
                collection: CollectionQuery::parse("collection:categories"),
            },
        ];
        let html = fill(
            "{{#each entries}}{{title}}{{/each}}|{{#each collection:categories}}<a href=\"{{url}}\">{{title}}</a>{{field:description}}{{/each}}|{{#each collection:missing}}{{title}}{{/each}}",
            &Values::new(),
            &Values::new(),
            &std::collections::HashSet::from(["description".into()]),
            &entries,
            &Values::new(),
            &Values::new(),
            &Default::default(),
            &Values::new(),
        );
        assert_eq!(
            html,
            "Home|<a href=\"/categories/food\">Food &amp; drink</a>&lt;script&gt;|"
        );
    }

    #[test]
    fn collection_references_are_deduplicated_across_theme_parts() {
        let theme = Theme {
            slug: "t".into(),
            name: "T".into(),
            page: "{{#each collection:news}}{{title}}{{/each}}{{header}}{{content}}{{footer}}"
                .into(),
            post: "{{#each collection:categories}}{{title}}{{/each}}{{#each collection:categories sort:title}}{{title}}{{/each}}{{#each collection:categories where:show_homepage}}{{title}}{{/each}}".into(),
            posts: HashMap::from([(
                "custom".into(),
                "{{#each collection:custom}}{{title}}{{/each}}".into(),
            )]),
            blocks: HashMap::new(),
            header: "{{ #each collection:categories }}{{title}}{{/each}}".into(),
            footer: "{{#each entries}}{{title}}{{/each}}".into(),
            has_css: false,
            not_found: None,
        };
        assert_eq!(
            referenced_collections(&theme, None, "entry", "", &std::collections::HashSet::new()),
            std::collections::BTreeSet::from([
                CollectionQuery::parse("collection:categories").unwrap(),
                CollectionQuery::parse("collection:news").unwrap(),
                CollectionQuery::parse("collection:categories sort:title").unwrap(),
                CollectionQuery::parse("collection:categories where:show_homepage").unwrap(),
            ])
        );
        assert_eq!(
            referenced_collections(
                &theme,
                Some("custom"),
                "entry",
                "",
                &std::collections::HashSet::new()
            ),
            std::collections::BTreeSet::from([
                CollectionQuery::parse("collection:categories").unwrap(),
                CollectionQuery::parse("collection:news").unwrap(),
                CollectionQuery::parse("collection:custom").unwrap(),
            ])
        );
        let entries = vec![Entry {
            vars: Values::from([("title".into(), "Category".into())]),
            fields: Values::new(),
            collection: CollectionQuery::parse("collection:categories"),
        }];
        let html = render_entry(
            &theme,
            None,
            "entry",
            "",
            &Values::new(),
            "",
            &Values::new(),
            &Default::default(),
            &entries,
            &Values::new(),
            &Values::new(),
            &Default::default(),
            &Values::new(),
        );
        assert_eq!(html, "CategoryCategory");
    }

    #[test]
    fn not_found_page_renders_collection_loops() {
        let theme = Theme {
            slug: "t".into(),
            name: "T".into(),
            page: "{{#each collection:news}}{{title}}{{/each}}".into(),
            post: "{{#each collection:posts}}{{title}}{{/each}}".into(),
            posts: HashMap::new(),
            blocks: HashMap::new(),
            header: "{{#each collection:city sort:title}}{{title}}{{/each}}".into(),
            footer: "{{#each collection:companies match:stadsdeel paginate limit:15}}{{title}}{{/each}}{{menu:footer}}".into(),
            has_css: false,
            not_found: Some(
                "<html><body>{{header}}<h1>{{title}}</h1>{{#each collection:city sort:title}}<a href=\"{{url}}\">{{title}}</a>{{/each}}{{footer}}</body></html>"
                    .into(),
            ),
        };
        assert_eq!(
            not_found_collections(&theme),
            std::collections::BTreeSet::from([CollectionQuery::parse(
                "collection:city sort:title"
            )
            .unwrap(),])
        );
        let entries = vec![Entry {
            vars: Values::from([
                ("title".into(), "Almere Stad".into()),
                ("url".into(), "/steden/almere-stad".into()),
            ]),
            fields: Values::new(),
            collection: CollectionQuery::parse("collection:city sort:title"),
        }];
        let html = render_not_found(
            &theme,
            &Values::from([("title".into(), "Page not found".into())]),
            &entries,
            &Values::from([("footer".into(), "footer-menu".into())]),
            &Values::new(),
            &Default::default(),
            &Values::new(),
        )
        .unwrap();
        assert_eq!(
            html,
            "<html><body>Almere Stad<h1>Page not found</h1><a href=\"/steden/almere-stad\">Almere Stad</a>footer-menu</body></html>"
        );
    }

    #[test]
    fn sibling_queries_follow_the_active_entry_and_shared_templates() {
        let mut theme = Theme {
            slug: "t".into(),
            name: "Test".into(),
            page: "{{content}}".into(),
            post: "{{#each entries}}{{title}}{{/each}}".into(),
            posts: HashMap::from([
                (
                    "news".into(),
                    "{{#each collection:news}}{{title}}{{/each}}".into(),
                ),
                (
                    "news-local".into(),
                    "{{ #each   entries  }}{{title}}{{/each}}".into(),
                ),
            ]),
            blocks: HashMap::new(),
            header: String::new(),
            footer: String::new(),
            has_css: false,
            not_found: None,
        };
        assert!(uses_siblings(&theme, None, "local", ""));
        assert!(!uses_siblings(&theme, Some("news"), "world", ""));
        assert!(uses_siblings(&theme, Some("news"), "local", ""));
        assert!(!uses_siblings(&theme, Some("news"), "local", "news"));
        theme.footer = "{{#each entries}}{{title}}{{/each}}".into();
        assert!(uses_siblings(&theme, Some("news"), "world", ""));
    }

    #[test]
    fn collection_post_templates_override_the_default_post_template() {
        let theme = Theme {
            slug: "t".into(),
            name: "T".into(),
            page: "{{content}}".into(),
            post: "Default {{title}}".into(),
            posts: HashMap::from([
                ("companies".into(), "Company {{title}}".into()),
                ("posts".into(), "Post {{field:intro}}".into()),
                ("posts-aanmelden".into(), "Landing {{title}}".into()),
            ]),
            blocks: HashMap::new(),
            header: String::new(),
            footer: String::new(),
            has_css: false,
            not_found: None,
        };
        let vars = Values::from([("title".into(), "Example".into())]);
        let fields = Values::from([("intro".into(), "Hello".into())]);
        for (collection, entry_slug, expected) in [
            (Some("companies"), "entry", "Company Example"),
            (Some("posts"), "entry", "Post Hello"),
            (Some("posts"), "aanmelden", "Landing Example"),
            (Some("missing"), "aanmelden", "Default Example"),
        ] {
            let html = render_entry(
                &theme,
                collection,
                entry_slug,
                "",
                &vars,
                "",
                &fields,
                &Default::default(),
                &[],
                &Values::new(),
                &Values::new(),
                &Default::default(),
                &Values::new(),
            );
            assert_eq!(html, expected);
        }
    }

    fn empty_block_scope() -> (
        Values,
        Values,
        std::collections::HashSet<String>,
        Values,
        Values,
    ) {
        (
            Values::new(),
            Values::new(),
            std::collections::HashSet::new(),
            Values::new(),
            Values::new(),
        )
    }

    #[test]
    fn blocks_render_with_theme_partials_or_defaults() {
        let (menus, site, site_html, plugins, vars) = empty_block_scope();
        let scope = BlockScope {
            entries: &[],
            menus: &menus,
            site: &site,
            site_html: &site_html,
            plugins: &plugins,
            vars: &vars,
        };
        let data = r#"[{"type":"heading","level":"h3","text":"Welkom"},{"type":"text","html":"<p>Body</p>"},{"type":"quote","text":"Mooi","cite":"Sanne"},{"type":"image","url":"/uploads/k/foto.jpg","alt":"Foto"},{"type":"divider"},{"type":"unknown"}]"#;
        let defaults = render_blocks(data, &HashMap::new(), &scope);
        assert!(defaults.contains("<h3>Welkom</h3>"));
        assert!(defaults.contains("<p>Body</p>"));
        assert!(defaults.contains("<blockquote><p>Mooi</p><cite>Sanne</cite></blockquote>"));
        assert!(defaults.contains(r#"<img src="/uploads/k/foto.jpg" alt="Foto">"#));
        assert!(defaults.contains("<hr>"));
        let themed = render_blocks(
            data,
            &HashMap::from([(
                "heading".into(),
                "<header class=\"x\">{{text}} ({{level}})</header>".into(),
            )]),
            &scope,
        );
        assert!(themed.contains("<header class=\"x\">Welkom (h3)</header>"));
        assert!(!themed.contains("<h3>"));
        let escaped = render_blocks(
            r#"[{"type":"heading","text":"<script>"}]"#,
            &HashMap::new(),
            &scope,
        );
        assert!(escaped.contains("&lt;script&gt;"));
        assert_eq!(render_blocks("not json", &HashMap::new(), &scope), "");
    }

    #[test]
    fn form_helpers_and_form_blocks_share_workspace_resolved_markers() {
        let (menus, site, site_html, plugins, vars) = empty_block_scope();
        let scope = BlockScope {
            entries: &[],
            menus: &menus,
            site: &site,
            site_html: &site_html,
            plugins: &plugins,
            vars: &vars,
        };
        let data = r#"[{"type":"form","form_id":"12"}]"#;
        assert_eq!(
            render_blocks(data, &HashMap::new(), &scope),
            "<!--ord-form:12-->"
        );
        let templates =
            HashMap::from([("form".into(), "<section>{{form:form_id}}</section>".into())]);
        assert_eq!(
            render_blocks(data, &templates, &scope),
            "<section><!--ord-form:12--></section>"
        );
        let html = fill(
            "{{form:12}}{{form:not-an-id}}",
            &Values::new(),
            &Values::new(),
            &Default::default(),
            &[],
            &menus,
            &site,
            &site_html,
            &plugins,
        );
        assert_eq!(html, "<!--ord-form:12-->");
    }

    #[test]
    fn block_partials_support_if_else_conditionals() {
        let (menus, site, site_html, plugins, vars) = empty_block_scope();
        let scope = BlockScope {
            entries: &[],
            menus: &menus,
            site: &site,
            site_html: &site_html,
            plugins: &plugins,
            vars: &vars,
        };
        let templates = HashMap::from([(
            "text-image".into(),
            concat!(
                "{{#if image}}<img src=\"{{image}}\">{{/if}}",
                "{{#if link_url}}<a href=\"{{link_url}}\">{{link_label}}</a>{{else}}geen-link{{/if}}",
                "{{#if items}}<ul>{{#each items}}<li>{{label}}</li>{{/each}}</ul>{{/if}}",
                "{{#if flag}}A{{#if image}}B{{else}}C{{/if}}D{{/if}}"
            )
            .into(),
        )]);
        let html = render_blocks(
            r#"[{"type":"text-image","heading":"Hallo","link_url":"","items":[],"flag":"true"},{"type":"text-image","image":"/uploads/k/f.jpg","link_url":"https://x.nl","link_label":"Lees","items":[{"label":"Een"}],"flag":"true"}]"#,
            &templates,
            &scope,
        );
        assert_eq!(html.matches("<img").count(), 1);
        assert!(html.contains(r#"<img src="/uploads/k/f.jpg">"#));
        assert_eq!(html.matches("<a href").count(), 1);
        assert!(html.contains("geen-link"));
        assert_eq!(html.matches("<li>").count(), 1);
        assert!(html.contains("ACD"));
        assert!(!html.contains("{{"));
    }

    #[test]
    fn block_partials_loop_referenced_collections() {
        let (menus, site, site_html, plugins, vars) = empty_block_scope();
        let query = CollectionQuery::parse("collection:posts limit:2").unwrap();
        let entries = [
            Entry {
                vars: Values::from([
                    ("title".into(), "Eerste".into()),
                    ("url".into(), "/nieuws/eerste".into()),
                ]),
                fields: Values::from([("bron".into(), "1Almere".into())]),
                collection: Some(query.clone()),
            },
            Entry {
                vars: Values::from([
                    ("title".into(), "Tweede".into()),
                    ("url".into(), "/nieuws/tweede".into()),
                ]),
                fields: Values::new(),
                collection: Some(query),
            },
            Entry {
                vars: Values::from([("title".into(), "Sibling".into())]),
                fields: Values::new(),
                collection: None,
            },
        ];
        let scope = BlockScope {
            entries: &entries,
            menus: &menus,
            site: &site,
            site_html: &site_html,
            plugins: &plugins,
            vars: &vars,
        };
        let templates = HashMap::from([(
            "nieuws".into(),
            "{{#each collection:posts limit:2}}<a href=\"{{url}}\">{{title}} — {{field:bron}}{{#if gesponsord}} (ad){{/if}}</a>{{/each}}".into(),
        )]);
        let html = render_blocks(r#"[{"type":"nieuws","heading":"x"}]"#, &templates, &scope);
        assert!(html.contains(r#"<a href="/nieuws/eerste">Eerste — 1Almere</a>"#));
        assert!(html.contains(r#"<a href="/nieuws/tweede">Tweede — </a>"#));
        assert!(!html.contains("Sibling"));
    }

    #[test]
    fn block_partial_queries_only_count_when_the_page_uses_the_block() {
        let theme = Theme {
            slug: "t".into(),
            name: "T".into(),
            page: "{{content}}".into(),
            post: "{{#each collection:city paginate limit:15}}{{title}}{{/each}}".into(),
            posts: HashMap::new(),
            blocks: HashMap::from([
                (
                    "list".into(),
                    "{{#each collection:companies paginate limit:15}}{{title}}{{/each}}".into(),
                ),
                ("cta".into(), "CTA {{heading}}".into()),
            ]),
            header: String::new(),
            footer: String::new(),
            has_css: false,
            not_found: None,
        };
        assert_eq!(
            referenced_collections(&theme, None, "entry", "", &std::collections::HashSet::new()),
            std::collections::BTreeSet::from([CollectionQuery::parse(
                "collection:city paginate limit:15"
            )
            .unwrap()])
        );
        let used = std::collections::HashSet::from(["list".to_owned(), "cta".to_owned()]);
        let collections = referenced_collections(&theme, None, "entry", "", &used);
        assert!(
            collections.contains(
                &CollectionQuery::parse("collection:companies paginate limit:15").unwrap()
            )
        );
        let values = Values::from([
            (
                "body".into(),
                r#"[{"type":"list","heading":"x"},{"type":"cta"},{"type":"text","html":"<p>b</p>"}]"#
                    .into(),
            ),
            ("notes".into(), "plain text".into()),
        ]);
        assert_eq!(
            used_block_types(&values),
            std::collections::HashSet::from([
                "list".to_owned(),
                "cta".to_owned(),
                "text".to_owned()
            ])
        );
    }

    #[test]
    fn block_partials_render_pagination_vars() {
        let (menus, site, site_html, plugins, _unused) = empty_block_scope();
        let vars = Values::from([
            ("pagination".into(), "true".into()),
            (
                "pagination_links".into(),
                r#"<a class="pagination-link" href="/?page=2">2</a>"#.into(),
            ),
            ("pagination_next_url".into(), "/?page=2".into()),
            ("results_empty".into(), "false".into()),
            ("results_total".into(), "42".into()),
        ]);
        let scope = BlockScope {
            entries: &[],
            menus: &menus,
            site: &site,
            site_html: &site_html,
            plugins: &plugins,
            vars: &vars,
        };
        let templates = HashMap::from([(
            "list".into(),
            concat!(
                "{{results_total}} gevonden",
                "{{#if results_empty}}leeg{{/if}}",
                "{{#if pagination}}<nav>{{pagination_links}}",
                "{{#if pagination_next_url}}<a href=\"{{pagination_next_url}}\">Volgende</a>{{/if}}",
                "{{/if}}"
            )
            .into(),
        )]);
        let html = render_blocks(r#"[{"type":"list"}]"#, &templates, &scope);
        assert!(html.contains("42 gevonden"));
        assert!(!html.contains("leeg"));
        assert!(html.contains(r#"<a class="pagination-link" href="/?page=2">2</a>"#));
        assert!(html.contains(r#"<a href="/?page=2">Volgende</a>"#));
    }

    #[test]
    fn loads_block_partials_from_folder_and_flat_files() {
        let dir = std::env::temp_dir().join(format!("ord-theme-test-{}", std::process::id()));
        let blocks_dir = dir.join("blocks");
        std::fs::create_dir_all(&blocks_dir).unwrap();
        std::fs::write(dir.join("page.html"), "{{content}}").unwrap();
        std::fs::write(dir.join("post.html"), "{{content}}").unwrap();
        std::fs::write(blocks_dir.join("cta.html"), "CTA {{heading}}").unwrap();
        std::fs::write(dir.join("block-hero.html"), "HERO {{text}}").unwrap();
        std::fs::write(dir.join("block-bad!.html"), "nope").unwrap();
        let theme = load_theme_at(&dir, "test-theme").unwrap();
        assert_eq!(theme.blocks["cta"], "CTA {{heading}}");
        assert_eq!(theme.blocks["hero"], "HERO {{text}}");
        assert!(!theme.blocks.contains_key("bad!"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn collection_sorting_and_limits_are_optional_and_use_fixed_sql() {
        let daily = CollectionQuery::parse("collection:companies sort:daily limit:3").unwrap();
        assert!(daily.daily);
        assert_eq!(daily.limit, 3);
        for extra in [
            "sort:title",
            "sort:daily",
            "skip:3",
            "paginate",
            "search:title",
        ] {
            assert!(
                CollectionQuery::parse(&format!("collection:companies sort:daily {extra}"))
                    .is_none()
            );
        }
        let recent = CollectionQuery::parse("collection:city").unwrap();
        assert!(!recent.daily);
        let alphabetical = CollectionQuery::parse("collection:city sort:title").unwrap();
        let limited = CollectionQuery::parse("collection:city limit:3 sort:title").unwrap();
        let filtered =
            CollectionQuery::parse("collection:city where:show_homepage sort:title limit:3")
                .unwrap();
        let negated =
            CollectionQuery::parse("collection:city where:!sponsored skip:1 limit:1").unwrap();
        let matched =
            CollectionQuery::parse("collection:city matchfield:stadsdeel limit:1").unwrap();
        assert!(
            CollectionQuery::parse("collection:companies related paginate limit:15")
                .unwrap()
                .related
        );
        assert!(CollectionQuery::parse("collection:companies related related").is_none());
        assert_eq!(matched.match_field.as_deref(), Some("stadsdeel"));
        assert!(CollectionQuery::parse("collection:city matchfield:bad.key").is_none());
        assert!(CollectionQuery::parse("collection:city matchfield:a matchfield:b").is_none());
        assert_eq!(recent.slug, "city");
        assert_eq!(alphabetical.slug, "city");
        assert_eq!(limited.slug, "city");
        assert_eq!(filtered.slug, "city");
        assert_eq!(recent.limit, 50);
        assert_eq!(alphabetical.limit, 50);
        assert_eq!(limited.limit, 3);
        assert_eq!(filtered.limit, 3);
        assert_eq!(negated.limit, 1);
        assert_eq!(negated.skip, 1);
        assert!(filtered.alphabetical);
        assert_eq!(
            filtered.filter.as_ref().map(|f| f.key.as_str()),
            Some("show_homepage")
        );
        assert_eq!(filtered.filter.as_ref().map(|f| f.negated), Some(false));
        assert_eq!(
            negated.filter.as_ref().map(|f| f.key.as_str()),
            Some("sponsored")
        );
        assert_eq!(negated.filter.as_ref().map(|f| f.negated), Some(true));
        assert_eq!(recent.order_by(), "e.updated_at DESC, e.id DESC");
        assert_eq!(alphabetical.order_by(), "e.title ASC, e.id ASC");
        for invalid in [
            "collection:",
            "collection:city sort:invalid",
            "collection:city sort:title extra",
            "collection:city limit:0",
            "collection:city limit:51",
            "collection:city limit:abc",
            "collection:city limit:3 limit:4",
            "collection:city where:",
            "collection:city where:!",
            "collection:city where:Show",
            "collection:city where:a.b",
            "collection:city where:ke-y",
            "collection:city where:a where:b",
            "collection:city skip:abc",
            "collection:city skip:1 skip:2",
        ] {
            assert!(CollectionQuery::parse(invalid).is_none());
        }
        let entries = vec![
            Entry {
                vars: Values::from([("title".into(), "Stad".into())]),
                fields: Values::new(),
                collection: Some(recent),
            },
            Entry {
                vars: Values::from([("title".into(), "Buiten".into())]),
                fields: Values::new(),
                collection: Some(alphabetical),
            },
            Entry {
                vars: Values::from([("title".into(), "Getoond".into())]),
                fields: Values::new(),
                collection: Some(filtered),
            },
        ];
        let html = fill(
            "{{#each collection:city}}{{title}}{{/each}}|{{#each collection:city sort:title}}{{title}}{{/each}}|{{#each collection:city where:show_homepage sort:title limit:3}}{{title}}{{/each}}",
            &Values::new(),
            &Values::new(),
            &Default::default(),
            &entries,
            &Values::new(),
            &Values::new(),
            &Default::default(),
            &Values::new(),
        );
        assert_eq!(html, "Stad|Buiten|Getoond");
    }

    #[test]
    fn search_fields_are_explicit_and_validated() {
        let query =
            CollectionQuery::parse("collection:companies search:title,stadsdeel paginate").unwrap();
        assert_eq!(query.search_fields, ["title", "stadsdeel"]);
        for invalid in [
            "search:",
            "search:title,",
            "search:a.b",
            "search:a search:b",
            "search:a,b,c,d,e,f,g,h,i",
        ] {
            assert!(CollectionQuery::parse(&format!("collection:companies {invalid}")).is_none());
        }
    }

    #[test]
    fn paginated_collections_can_match_the_current_entry_title() {
        let query = CollectionQuery::parse(
            "collection:companies match:stadsdeel paginate limit:15 where:verified",
        )
        .unwrap();
        assert_eq!(query.match_title.as_deref(), Some("stadsdeel"));
        assert_eq!(query.limit, 15);
        assert!(query.paginated);
        assert_eq!(query.filter.unwrap().key, "verified");
        for invalid in [
            "collection:companies paginate paginate",
            "collection:companies paginate skip:0",
            "collection:companies skip:1 paginate",
            "collection:companies match:",
            "collection:companies match:stadsdeel match:categorie",
            "collection:companies match:a.b",
            "collection:companies match:stadsdeel'--",
            "collection:companies limit:50 limit:15",
        ] {
            assert!(CollectionQuery::parse(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn same_field_keeps_entries_sharing_the_current_field_value() {
        let query = CollectionQuery::parse("collection:companies same:stadsdeel limit:6").unwrap();
        assert_eq!(query.same_field.as_deref(), Some("stadsdeel"));
        assert_eq!(query.limit, 6);
        let nonempty = CollectionQuery::parse("collection:categories nonempty sort:title").unwrap();
        assert!(nonempty.nonempty);
        assert!(CollectionQuery::parse("collection:categories nonempty nonempty").is_none());
        for invalid in [
            "collection:companies same:",
            "collection:companies same:stadsdeel same:categorie",
            "collection:companies same:a.b",
            "collection:companies same:stadsdeel'--",
        ] {
            assert!(CollectionQuery::parse(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn theme_slugs_and_names_are_safe() {
        assert!(valid_slug("my-theme"));
        for slug in ["", "My-Theme", "-bad", "../etc", "a/b"] {
            assert!(!valid_slug(slug), "{slug}");
        }
        assert_eq!(theme_name("/*\nTheme Name: Bright\n*/", "bright"), "Bright");
        assert_eq!(theme_name("body{}", "plain"), "plain");
        assert_eq!(
            theme_name("Theme Name: <script>alert(1)</script>", "x"),
            "x"
        );
    }
}
