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

/// theme.head — meta description, keywords, Open Graph and Twitter tags.
#[no_mangle]
pub extern "C" fn theme_head(ptr: i32, len: i32) -> i64 {
    let input = input(ptr, len);
    let data = &input["data"];
    let title = data["title"].as_str().unwrap_or("");
    let url = data["url"].as_str().unwrap_or("");
    let base_url = data["base_url"].as_str().unwrap_or("");
    let domain = data["domain"].as_str().unwrap_or("");
    let fields = &data["fields"];

    // Per-entry override fields win over the workspace defaults.
    let description = fields["plugin_ord_seo_seo_description"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| setting(&input, "default_description"));
    let og_title = fields["plugin_ord_seo_seo_title"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(title);
    let image = fields["plugin_ord_seo_og_image"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| setting(&input, "default_image"));
    let keywords = setting(&input, "keywords");
    let twitter = setting(&input, "twitter").trim_start_matches('@');

    let mut html = String::new();
    if !description.is_empty() {
        html.push_str(&format!(
            "<meta name=\"description\" content=\"{}\">",
            attr(description)
        ));
    }
    if !keywords.is_empty() {
        html.push_str(&format!(
            "<meta name=\"keywords\" content=\"{}\">",
            attr(keywords)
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
    if !description.is_empty() {
        html.push_str(&format!(
            "<meta property=\"og:description\" content=\"{}\">",
            attr(description)
        ));
        html.push_str(&format!(
            "<meta name=\"twitter:description\" content=\"{}\">",
            attr(description)
        ));
    }
    if !url.is_empty() {
        html.push_str(&format!(
            "<meta property=\"og:url\" content=\"{}\">",
            attr(&absolute(base_url, domain, url))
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
    }
    html.push_str("<meta property=\"og:type\" content=\"website\">");
    if !twitter.is_empty() {
        html.push_str(&format!(
            "<meta name=\"twitter:creator\" content=\"@{}\">",
            attr(twitter)
        ));
    }
    respond(&json!({"html": html}))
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
