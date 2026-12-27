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

    // LocalBusiness JSON-LD structured data.
    if matches!(setting(&input, "local_enabled"), "true" | "1" | "on" | "yes") {
        let local = |key: &str| setting(&input, key).trim();
        let mut business = serde_json::Map::new();
        business.insert("@context".into(), json!("https://schema.org"));
        let kind = local("local_type");
        business.insert(
            "@type".into(),
            json!(if kind.is_empty() { "LocalBusiness" } else { kind }),
        );
        let name = local("local_name");
        let site_title = data["site_title"].as_str().unwrap_or("");
        business.insert(
            "name".into(),
            json!(if !name.is_empty() {
                name
            } else if !site_title.is_empty() {
                site_title
            } else {
                title
            }),
        );
        for (key, prop) in [
            ("local_phone", "telephone"),
            ("local_email", "email"),
            ("local_price_range", "priceRange"),
        ] {
            let value = local(key);
            if !value.is_empty() {
                business.insert(prop.into(), json!(value));
            }
        }
        let site_url = if !domain.is_empty() {
            format!("https://{}", domain.trim_end_matches('/'))
        } else {
            base_url.trim_end_matches('/').to_owned()
        };
        if !site_url.is_empty() {
            business.insert("url".into(), json!(site_url));
        }
        let local_image = local("local_image");
        if !local_image.is_empty() {
            business.insert(
                "image".into(),
                json!(absolute(base_url, domain, local_image)),
            );
        }
        let (street, city, zip, country) = (
            local("local_street"),
            local("local_city"),
            local("local_zip"),
            local("local_country"),
        );
        if !(street.is_empty() && city.is_empty() && zip.is_empty() && country.is_empty()) {
            let mut address = serde_json::Map::new();
            address.insert("@type".into(), json!("PostalAddress"));
            for (prop, value) in [
                ("streetAddress", street),
                ("addressLocality", city),
                ("postalCode", zip),
                ("addressCountry", country),
            ] {
                if !value.is_empty() {
                    address.insert(prop.into(), json!(value));
                }
            }
            business.insert("address".into(), Value::Object(address));
        }
        let mut specs = Vec::new();
        for (key, day) in [
            ("local_hours_mo", "Monday"),
            ("local_hours_tu", "Tuesday"),
            ("local_hours_we", "Wednesday"),
            ("local_hours_th", "Thursday"),
            ("local_hours_fr", "Friday"),
            ("local_hours_sa", "Saturday"),
            ("local_hours_su", "Sunday"),
        ] {
            let value = local(key);
            if value.is_empty() {
                continue;
            }
            let mut spec = serde_json::Map::new();
            spec.insert("@type".into(), json!("OpeningHoursSpecification"));
            spec.insert(
                "dayOfWeek".into(),
                json!(format!("https://schema.org/{day}")),
            );
            let (opens, closes) = value
                .split_once('-')
                .map_or((value, ""), |(opens, closes)| (opens, closes));
            let (opens, closes) = (opens.trim(), closes.trim());
            if !opens.is_empty() {
                spec.insert("opens".into(), json!(opens));
            }
            if !closes.is_empty() {
                spec.insert("closes".into(), json!(closes));
            }
            specs.push(Value::Object(spec));
        }
        if !specs.is_empty() {
            business.insert("openingHoursSpecification".into(), json!(specs));
        }
        let ld = Value::Object(business).to_string().replace("</", "<\\/");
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
