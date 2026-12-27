//! Ord SEO — example plugin.
//!
//! ABI contract with the Ord host:
//! - `alloc(len) -> ptr` gives the host a scratch buffer to write JSON input.
//! - Every hook is an exported `extern "C" fn(ptr, len) -> i64`. The return
//!   packs `(output_ptr << 32) | output_len`; `0` means "no output".
//! - Input is `{"plugin": id, "settings": {...}, "data": <hook payload>}`.
//! - Transform hooks must return a JSON object that replaces `data`.
//! - `theme.head` / `theme.footer` / `admin.dashboard` return `{"html": "..."}`.
//! - `admin.navigation` returns `[{"label": "...", "url": "/ord-manage/..."}]`.
//! - Any extra `fn_*` export becomes a `{{plugin:name}}` template variable and
//!   returns a raw string (not JSON).

use serde_json::{json, Value};
use std::slice;

mod schema;

#[no_mangle]
pub extern "C" fn alloc(len: i32) -> i32 {
    let mut buffer = Vec::<u8>::with_capacity(len.max(1) as usize);
    let pointer = buffer.as_mut_ptr();
    std::mem::forget(buffer);
    pointer as i32
}

#[link(wasm_import_module = "env")]
extern "C" {
    fn ord_log(ptr: i32, len: i32);
}

fn log(message: &str) {
    unsafe { ord_log(message.as_ptr() as i32, message.len() as i32) }
}

fn input(ptr: i32, len: i32) -> Value {
    let bytes = unsafe { slice::from_raw_parts(ptr as *const u8, len as usize) };
    serde_json::from_slice(bytes).unwrap_or(Value::Null)
}

fn pack(bytes: &[u8]) -> i64 {
    if bytes.is_empty() {
        return 0;
    }
    let mut buffer = bytes.to_vec();
    let pointer = buffer.as_mut_ptr() as i64;
    let length = buffer.len() as i64;
    std::mem::forget(buffer);
    (pointer << 32) | length
}

fn respond(value: &Value) -> i64 {
    pack(value.to_string().as_bytes())
}

fn respond_text(text: &str) -> i64 {
    pack(text.as_bytes())
}

fn attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn setting<'a>(input: &'a Value, key: &str) -> &'a str {
    input["settings"][key].as_str().unwrap_or("")
}

/// content.before_save — trims field values before they are stored.
#[no_mangle]
pub extern "C" fn content_before_save(ptr: i32, len: i32) -> i64 {
    let input = input(ptr, len);
    let Value::Object(mut data) = input["data"].clone() else {
        return 0;
    };
    for value in data.values_mut() {
        if let Some(text) = value.as_str() {
            *value = Value::String(text.trim().to_owned());
        }
    }
    respond(&Value::Object(data))
}

/// content.after_save — notification hook; returning 0 keeps things quiet.
#[no_mangle]
pub extern "C" fn content_after_save(ptr: i32, len: i32) -> i64 {
    let input = input(ptr, len);
    log(&format!("ord-seo: saved entry {}", input["data"]["id"]));
    0
}

/// content.before_render — the meta title overrides the rendered title,
/// so `<title>` and the page heading reflect the SEO title.
#[no_mangle]
pub extern "C" fn content_before_render(ptr: i32, len: i32) -> i64 {
    let input = input(ptr, len);
    let Value::Object(mut data) = input["data"].clone() else {
        return 0;
    };
    let seo_title = data["data"]["plugin_ord_seo_seo_title"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_owned();
    if !seo_title.is_empty() {
        data.insert("title".into(), Value::String(seo_title));
    }
    respond(&Value::Object(data))
}

/// theme.head — meta description, canonical URL, Open Graph and
/// Twitter tags.
///
/// Fallback order:
/// - title:       social title → meta title → page title
/// - description: social description → meta description → page excerpt →
///   workspace default description
/// - image:       social image → entry featured image → workspace default
///   image
/// - url:         canonical URL (public domain when configured)
#[no_mangle]
pub extern "C" fn theme_head(ptr: i32, len: i32) -> i64 {
    let input = input(ptr, len);
    let data = &input["data"];
    let title = data["title"].as_str().unwrap_or("");
    let url = data["url"].as_str().unwrap_or("");
    let base_url = data["base_url"].as_str().unwrap_or("");
    let domain = data["domain"].as_str().unwrap_or("");
    let fields = &data["fields"];

    let field = |key: &str| -> &str {
        fields[key].as_str().unwrap_or("").trim()
    };

    // Meta description: meta description → excerpt → workspace default.
    let excerpt = excerpt_of(fields);
    let description = {
        let own = field("plugin_ord_seo_seo_description");
        if !own.is_empty() {
            own
        } else if !excerpt.is_empty() {
            &excerpt
        } else {
            setting(&input, "default_description")
        }
    };

    // Social tags: dedicated social fields first, then the meta chain.
    let og_title = {
        let own = field("plugin_ord_seo_og_title");
        if !own.is_empty() {
            own
        } else {
            let meta = field("plugin_ord_seo_seo_title");
            if !meta.is_empty() { meta } else { title }
        }
    };
    let og_description = {
        let own = field("plugin_ord_seo_og_description");
        if !own.is_empty() { own } else { description }
    };
    let featured = featured_image(fields);
    let image = {
        let own = field("plugin_ord_seo_og_image");
        if !own.is_empty() {
            own
        } else if !featured.is_empty() {
            &featured
        } else {
            setting(&input, "default_image")
        }
    };
    let twitter = setting(&input, "twitter").trim_start_matches('@');

    let mut html = String::new();
    if !description.is_empty() {
        html.push_str(&format!(
            "<meta name=\"description\" content=\"{}\">",
            attr(description)
        ));
    }
    if !url.is_empty() {
        let canonical = if !domain.is_empty() {
            format!("https://{}{}", domain.trim_end_matches('/'), url)
        } else {
            absolute(base_url, domain, url)
        };
        html.push_str(&format!(
            "<link rel=\"canonical\" href=\"{}\">",
            attr(&canonical)
        ));
        html.push_str(&format!(
            "<meta property=\"og:url\" content=\"{}\">",
            attr(&canonical)
        ));
    }
    if !og_title.is_empty() {
        html.push_str(&format!(
            "<meta property=\"og:title\" content=\"{}\">",
            attr(og_title)
        ));
        html.push_str(&format!(
            "<meta name=\"twitter:title\" content=\"{}\">",
            attr(og_title)
        ));
    }
    if !og_description.is_empty() {
        html.push_str(&format!(
            "<meta property=\"og:description\" content=\"{}\">",
            attr(og_description)
        ));
        html.push_str(&format!(
            "<meta name=\"twitter:description\" content=\"{}\">",
            attr(og_description)
        ));
    }
    if !image.is_empty() {
        html.push_str("<meta name=\"twitter:card\" content=\"summary_large_image\">");
        let image_url = absolute(base_url, domain, image);
        html.push_str(&format!(
            "<meta property=\"og:image\" content=\"{}\">",
            attr(&image_url)
        ));
        html.push_str(&format!(
            "<meta name=\"twitter:image\" content=\"{}\">",
            attr(&image_url)
        ));
    } else {
        html.push_str("<meta name=\"twitter:card\" content=\"summary\">");
    }
    html.push_str("<meta property=\"og:type\" content=\"website\">");
    if !twitter.is_empty() {
        html.push_str(&format!(
            "<meta name=\"twitter:creator\" content=\"@{}\">",
            attr(twitter)
        ));
    }

    if let Some(graph) = schema::graph(&input, description, image) {
        let ld = graph
            .to_string()
            .replace('<', "\\u003c")
            .replace('>', "\\u003e")
            .replace('&', "\\u0026");
        html.push_str(&format!(
            "<script type=\"application/ld+json\">{ld}</script>"
        ));
    }
    respond(&json!({"html": html}))
}

/// Short plain-text excerpt from the entry's `excerpt` or `content` field,
/// used as a description fallback.
fn excerpt_of(fields: &Value) -> String {
    for key in ["excerpt", "content"] {
        if let Some(text) = fields[key].as_str() {
            let text = plain_text(text, 160);
            if !text.is_empty() {
                return text;
            }
        }
    }
    String::new()
}

/// Strips HTML tags and collapses whitespace, truncating at a word boundary.
fn plain_text(html: &str, max: usize) -> String {
    let mut text = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => text.push(c),
            _ => {}
        }
    }
    let text = text
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");
    let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max {
        return text;
    }
    let clipped: String = text.chars().take(max).collect();
    match clipped.rfind(' ') {
        Some(end) => format!("{}…", clipped[..end].trim_end()),
        None => clipped,
    }
}

/// The entry's featured image: the first non-plugin field value pointing at
/// an uploaded asset, preferring keys that name an image.
fn featured_image(fields: &Value) -> String {
    let is_upload = |key: &str, value: &Value| {
        !key.starts_with("plugin_")
            && value.as_str().is_some_and(|s| s.starts_with("/uploads/"))
    };
    if let Some(map) = fields.as_object() {
        for (key, value) in map {
            if (key.contains("image") || key.contains("cover") || key.contains("featured"))
                && is_upload(key, value)
            {
                return value.as_str().unwrap_or_default().to_owned();
            }
        }
        for (key, value) in map {
            if is_upload(key, value) {
                return value.as_str().unwrap_or_default().to_owned();
            }
        }
    }
    String::new()
}

/// Social scrapers need absolute URLs. Prefer the host actually serving the
/// page so previews work; fall back to the workspace domain, then the raw path.
fn absolute(base_url: &str, domain: &str, path: &str) -> String {
    if path.starts_with("http://") || path.starts_with("https://") {
        return path.to_owned();
    }
    if !base_url.is_empty() {
        return format!("{}{}", base_url.trim_end_matches('/'), path);
    }
    if !domain.is_empty() {
        return format!("https://{}{}", domain.trim_end_matches('/'), path);
    }
    path.to_owned()
}

/// admin.navigation — adds a link to the plugin's settings page.
#[no_mangle]
pub extern "C" fn admin_navigation(_ptr: i32, _len: i32) -> i64 {
    respond(&json!([{
        "label": "Ord SEO",
        "url": "/ord-manage/plugins/ord-seo/settings"
    }]))
}

/// admin.dashboard — a small widget on the dashboard.
#[no_mangle]
pub extern "C" fn admin_dashboard(_ptr: i32, _len: i32) -> i64 {
    respond(&json!({"html":
        "<section class=\"card\"><p class=\"eyebrow\">PLUGIN</p>\
         <h2>Ord SEO</h2>\
         <p>Meta tags and Open Graph cards are active on public pages.</p>\
         <a class=\"site-action mt-4\" href=\"/ord-manage/plugins/ord-seo/settings\">SEO settings</a>\
         </section>"
    }))
}

/// {{plugin:word_count}} — counts words in the `content` field.
#[no_mangle]
pub extern "C" fn fn_word_count(ptr: i32, len: i32) -> i64 {
    let input = input(ptr, len);
    let text = input["data"]["fields"]["content"].as_str().unwrap_or("");
    respond_text(&text.split_whitespace().count().to_string())
}

/// sitemap — returns `{"xml": ...}` with a `<urlset>` of published entries.
///
/// Settings:
/// - `sitemap_enabled` must be truthy, otherwise the hook stays silent.
/// - `sitemap_collections` is a comma-separated list of collection ids to
///   include. Absent means all collections; an empty list excludes all.
#[no_mangle]
pub extern "C" fn sitemap(ptr: i32, len: i32) -> i64 {
    let input = input(ptr, len);
    if !matches!(setting(&input, "sitemap_enabled"), "true" | "1" | "on" | "yes") {
        return 0;
    }
    let include: Option<Vec<String>> = input["settings"]
        .get("sitemap_collections")
        .and_then(Value::as_str)
        .map(|csv| {
            csv.split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect()
        });
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\" xmlns:image=\"http://www.google.com/schemas/sitemap-image/1.1\">\n",
    );
    if let Some(entries) = input["data"]["entries"].as_array() {
        for entry in entries {
            let collection = entry["collection"].as_u64().unwrap_or(0).to_string();
            if let Some(ids) = &include {
                if !ids.iter().any(|id| *id == collection) {
                    continue;
                }
            }
            let url = entry["url"].as_str().unwrap_or("").trim();
            if url.is_empty() {
                continue;
            }
            xml.push_str(&format!("  <url><loc>{}</loc>", attr(url)));
            let updated = entry["updated"].as_str().unwrap_or("").trim();
            if !updated.is_empty() {
                xml.push_str(&format!("<lastmod>{}</lastmod>", attr(updated)));
            }
            let image = entry["image"].as_str().unwrap_or("").trim();
            if !image.is_empty() {
                xml.push_str(&format!(
                    "<image:image><image:loc>{}</image:loc></image:image>",
                    attr(image)
                ));
            }
            xml.push_str("</url>\n");
        }
    }
    xml.push_str("</urlset>\n");
    respond(&json!({"xml": xml}))
}

/// robots — returns `{"text": ...}` for the site's robots.txt.
///
/// Settings:
/// - `robots_enabled` must be truthy, otherwise the hook stays silent.
/// - `robots_content` is an advanced override that replaces the default
///   body, which disallows the admin dashboard (`/ord-manage/`).
///   A `Sitemap:` line is appended when the sitemap is enabled and no
///   `Sitemap:` line is already present.
#[no_mangle]
pub extern "C" fn robots(ptr: i32, len: i32) -> i64 {
    let input = input(ptr, len);
    if !matches!(setting(&input, "robots_enabled"), "true" | "1" | "on" | "yes") {
        return 0;
    }
    let custom = setting(&input, "robots_content").trim();
    let mut text = if custom.is_empty() {
        String::from("User-agent: *\nDisallow: /ord-manage/\nAllow: /\n")
    } else {
        format!("{custom}\n")
    };
    let domain = input["data"]["domain"]
        .as_str()
        .unwrap_or("")
        .trim_end_matches('/');
    if matches!(setting(&input, "sitemap_enabled"), "true" | "1" | "on" | "yes")
        && !domain.is_empty()
        && !custom.to_lowercase().contains("sitemap:")
    {
        text.push_str(&format!("Sitemap: {domain}/sitemap.xml\n"));
    }
    respond(&json!({"text": text}))
}

/// Optional Markdown guide for language-model consumers; not crawler access control.
#[no_mangle]
pub extern "C" fn llms(ptr: i32, len: i32) -> i64 {
    let input = input(ptr, len);
    if setting(&input, "llms_enabled") != "true" {
        return 0;
    }
    let custom = setting(&input, "llms_content").trim();
    if !custom.is_empty() {
        return respond(&json!({"text": format!("{custom}\n")}));
    }
    let inline = |value: &str| value.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = inline(input["data"]["site_title"].as_str().unwrap_or("Website"));
    let mut text = format!("# {title}\n");
    let description = inline(setting(&input, "default_description"));
    if !description.is_empty() {
        text.push_str(&format!("\n> {description}\n"));
    }
    if let Some(entries) = input["data"]["entries"].as_array() {
        if !entries.is_empty() {
            text.push_str("\n## Pages\n\n");
        }
        for entry in entries {
            let title = inline(entry["title"].as_str().unwrap_or(""))
                .replace('\\', "\\\\").replace('[', "\\[").replace(']', "\\]");
            let url = entry["url"].as_str().unwrap_or("");
            if !title.is_empty() && (url.starts_with("https://") || url.starts_with("http://")) {
                text.push_str(&format!("- [{title}]({url})\n"));
            }
        }
    }
    let domain = input["data"]["domain"].as_str().unwrap_or("").trim_end_matches('/');
    if setting(&input, "sitemap_enabled") == "true" && !domain.is_empty() {
        text.push_str(&format!("\n## Resources\n\n- [XML sitemap]({domain}/sitemap.xml)\n"));
    }
    respond(&json!({"text": text}))
}

/// `not_found` — overrides the 404 page title when configured.
#[no_mangle]
pub extern "C" fn not_found(ptr: i32, len: i32) -> i64 {
    let input = input(ptr, len);
    let title = setting(&input, "not_found_title").trim();
    if title.is_empty() {
        return 0;
    }
    respond(&json!({"title": title}))
}

/// The host persists opt-in public 404 events; the plugin cannot write the database.
#[no_mangle]
pub extern "C" fn request_not_found(ptr: i32, len: i32) -> i64 {
    let input = input(ptr, len);
    if !matches!(setting(&input, "monitor_404_enabled"), "true" | "1" | "on" | "yes") {
        return 0;
    }
    respond(&json!({"record": true}))
}
