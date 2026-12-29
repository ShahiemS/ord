use super::{entry_url, valid_pattern, web};
use crate::auth::content;
use serde_json::Value;
use sqlx::{MySqlPool, Row};
use std::fmt::Write;

/// Original single-file input for third-party WASM providers only.
pub(in crate::auth) async fn legacy_data(
    pool: &MySqlPool,
    workspace_id: u64,
    request_base: &str,
) -> Result<Value, sqlx::Error> {
    let rows = sqlx::query(&crate::db::sql("SELECT e.id AS entry_id, e.title, e.slug, DATE_FORMAT(e.updated_at, '%Y-%m-%d') AS updated, CAST(e.data AS CHAR) AS data, t.id AS collection_id, t.permalink_pattern, t.permalink_slash, w.homepage_entry_id, w.domain FROM content_entries e JOIN content_types t ON t.id = e.content_type_id JOIN workspaces w ON w.id = t.workspace_id WHERE t.workspace_id = ? AND e.status = 'published' AND e.hidden = 0 ORDER BY e.updated_at DESC LIMIT 10000"))
        .bind(workspace_id).fetch_all(pool).await?;
    let domain = rows
        .first()
        .and_then(|row| row.get::<Option<String>, _>("domain"))
        .unwrap_or_default();
    let homepage = rows
        .first()
        .and_then(|row| row.get::<Option<u64>, _>("homepage_entry_id"));
    let base = if domain.is_empty() {
        request_base.trim_end_matches('/').to_owned()
    } else {
        format!("https://{domain}")
    };
    let entries = rows
        .iter()
        .filter_map(|row| {
            let entry_id: u64 = row.get("entry_id");
            let slug: String = row.get("slug");
            let pattern: String = row
                .get::<Option<String>, _>("permalink_pattern")
                .unwrap_or_default();
            let path = if Some(entry_id) == homepage {
                "/".to_owned()
            } else {
                let mut path = pattern.replace("{slug}", &slug);
                if row.get::<i32, _>("permalink_slash") != 0 {
                    path.push('/');
                }
                path
            };
            if path.is_empty() {
                return None;
            }
            let data: serde_json::Value = row
                .get::<Option<String>, _>("data")
                .and_then(|data| serde_json::from_str(&data).ok())
                .unwrap_or_default();
            let image = data
                .as_object()
                .into_iter()
                .flat_map(|data| data.values())
                .filter_map(serde_json::Value::as_str)
                .find(|value| value.starts_with("/uploads/"))
                .map(|value| format!("{base}{value}"))
                .unwrap_or_default();
            Some(serde_json::json!({
                "url": format!("{base}{path}"),
                "path": path,
                "collection": row.get::<u64, _>("collection_id"),
                "title": row.get::<String, _>("title"),
                "updated": row.get::<String, _>("updated"),
                "image": image,
            }))
        })
        .collect::<Vec<_>>();
    Ok(serde_json::json!({ "domain": base, "entries": entries }))
}

const XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>"#;
const NS: &str = "http://www.sitemaps.org/schemas/sitemap/0.9";
const MAX_PARTS: usize = 50_000;

fn page_size(settings: &Value) -> u32 {
    settings["sitemap_page_size"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .filter(|n| matches!(n, 100 | 500 | 1000 | 2500 | 5000))
        .unwrap_or(1000)
}

// Reserve a final numeric segment for the part number. A collection such as
// "events-2026" always uses "sitemap-events-2026-1.xml", even for one part.
fn numeric_suffix(slug: &str) -> Option<(&str, &str)> {
    slug.rsplit_once('-')
        .filter(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

fn filename(slug: &str, part: u32, split: bool) -> String {
    if split || numeric_suffix(slug).is_some() {
        format!("/sitemap-{slug}-{part}.xml")
    } else {
        format!("/sitemap-{slug}.xml")
    }
}

fn child(path: &str) -> Option<(&str, u32)> {
    let stem = path.strip_prefix("/sitemap-")?.strip_suffix(".xml")?;
    let (slug, part) = if let Some((slug, n)) = numeric_suffix(stem) {
        if n.starts_with('0') {
            return None;
        }
        (slug, n.parse::<u32>().ok()?)
    } else {
        (stem, 1)
    };
    (content::valid_key(slug, b'-') && part <= MAX_PARTS as u32).then_some((slug, part))
}

pub(super) fn is_path(path: &str) -> bool {
    path == "/sitemap.xml" || child(path).is_some()
}

struct Collection {
    id: u64,
    slug: String,
    pattern: Option<String>,
    slash: bool,
}

pub(in crate::auth) async fn render(
    pool: &MySqlPool,
    workspace_id: u64,
    request_base: &str,
    path: &str,
    settings: &Value,
) -> Result<Option<String>, sqlx::Error> {
    let site = sqlx::query(&crate::db::sql(
        "SELECT domain, homepage_entry_id FROM workspaces WHERE id = ? AND noindex = 0",
    ))
    .bind(workspace_id)
    .fetch_optional(pool)
    .await?;
    let Some(site) = site else { return Ok(None) };
    let base = match site.get::<Option<&str>, _>("domain") {
        Some(domain) if !domain.is_empty() => format!("https://{domain}"),
        _ => request_base.trim_end_matches('/').to_owned(),
    };
    let home = site.get::<Option<u64>, _>("homepage_entry_id");
    let limit = page_size(settings);
    // Missing selection means all. Saving an unchecked list means none.
    let selected = settings.get("sitemap_collections").map(|value| {
        value
            .as_str()
            .unwrap_or_default()
            .split(',')
            .filter_map(|s| s.trim().parse::<u64>().ok())
            .collect::<std::collections::HashSet<_>>()
    });
    let rows = sqlx::query(&crate::db::sql(
        "SELECT id, slug, permalink_pattern, permalink_slash FROM content_types WHERE workspace_id = ? ORDER BY slug",
    )).bind(workspace_id).fetch_all(pool).await?;
    let collections: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            let id = row.get("id");
            let slug: String = row.get("slug");
            if !content::valid_key(&slug, b'-')
                || selected.as_ref().is_some_and(|ids| !ids.contains(&id))
            {
                return None;
            }
            Some(Collection {
                id,
                slug,
                pattern: row
                    .get::<Option<String>, _>("permalink_pattern")
                    .filter(|p| valid_pattern(p)),
                slash: row.get::<i32, _>("permalink_slash") != 0,
            })
        })
        .collect();
    if path == "/sitemap.xml" {
        return index(pool, &base, &collections, home, limit)
            .await
            .map(Some);
    }
    let Some((slug, part)) = child(path) else {
        return Ok(None);
    };
    let Some(collection) = collections.iter().find(|c| c.slug == slug) else {
        return Ok(None);
    };
    urlset(pool, &base, collection, home, limit, part, path).await
}

// Use the same visibility predicate for summaries and URL pages. The published
// homepage is routable at / even when its collection has no permalink pattern.
fn visibility<'a>(
    query: &mut sqlx::QueryBuilder<'a, sqlx::MySql>,
    collections: &[Collection],
    home: Option<u64>,
) {
    query.push(" WHERE e.status = 'published' AND e.hidden = 0 AND e.content_type_id IN (");
    let mut ids = query.separated(", ");
    for c in collections {
        ids.push_bind(c.id);
    }
    query
        .push(") AND (e.id = ")
        .push_bind(home)
        .push(" OR (e.slug REGEXP '^[a-z0-9]+(-[a-z0-9]+)*$'");
    for c in collections.iter().filter(|c| c.pattern.is_none()) {
        query.push(" AND e.content_type_id <> ").push_bind(c.id);
    }
    query.push("))");
}

async fn index(
    pool: &MySqlPool,
    base: &str,
    collections: &[Collection],
    home: Option<u64>,
    limit: u32,
) -> Result<String, sqlx::Error> {
    let mut xml = format!("{XML}\n<sitemapindex xmlns=\"{NS}\">\n");
    if !collections.is_empty() {
        // Compute lastmod for each actual file, without loading entry JSON or
        // sorting URLs by modification time (which would move them on edits).
        let mut query = sqlx::QueryBuilder::new(crate::db::sql(
            "SELECT cid, CAST(part AS UNSIGNED) AS part_no, DATE_FORMAT(MAX(modified), '%Y-%m-%dT%H:%i:%sZ') AS lastmod
             FROM (SELECT e.content_type_id AS cid, e.updated_at AS modified,
                    (ROW_NUMBER() OVER (PARTITION BY e.content_type_id ORDER BY e.id) - 1) DIV ",
        ));
        query
            .push_bind(limit)
            .push(crate::db::sql(" AS part FROM content_entries e"));
        visibility(&mut query, collections, home);
        query.push(") AS ranked GROUP BY cid, part ORDER BY cid, part LIMIT 50001");
        let rows = query.build().fetch_all(pool).await?;
        if rows.len() > MAX_PARTS {
            return Err(sqlx::Error::Protocol(
                "Sitemap index exceeds 50,000 files".into(),
            ));
        }
        let by_id: std::collections::HashMap<_, _> =
            collections.iter().map(|c| (c.id, &c.slug)).collect();
        for (i, row) in rows.iter().enumerate() {
            let id: u64 = row.get("cid");
            let part = row.get::<u64, _>("part_no") as u32 + 1;
            let split = part > 1
                || rows
                    .get(i + 1)
                    .is_some_and(|next| next.get::<u64, _>("cid") == id);
            let name = filename(by_id[&id], part, split);
            writeln!(
                xml,
                "<sitemap><loc>{}</loc><lastmod>{}</lastmod></sitemap>",
                web::escape(&format!("{base}{name}")),
                row.get::<&str, _>("lastmod")
            )
            .unwrap();
        }
    }
    xml.push_str("</sitemapindex>\n");
    Ok(xml)
}

async fn urlset(
    pool: &MySqlPool,
    base: &str,
    collection: &Collection,
    home: Option<u64>,
    limit: u32,
    part: u32,
    path: &str,
) -> Result<Option<String>, sqlx::Error> {
    let mut query = sqlx::QueryBuilder::new(crate::db::sql(
        "SELECT e.id, e.slug, DATE_FORMAT(e.updated_at, '%Y-%m-%dT%H:%i:%sZ') AS lastmod,
          CAST(LEFT(JSON_UNQUOTE(JSON_EXTRACT(e.data,
                JSON_UNQUOTE(JSON_SEARCH(e.data, 'one', '/uploads/%')))), 2048) AS CHAR) AS image
         FROM content_entries e",
    ));
    visibility(&mut query, std::slice::from_ref(collection), home);
    query
        .push(" ORDER BY e.id LIMIT ")
        .push_bind(limit + 1)
        .push(" OFFSET ")
        .push_bind(u64::from(part - 1) * u64::from(limit));
    let rows = query.build().fetch_all(pool).await?;
    let split = part > 1 || rows.len() > limit as usize;
    if rows.is_empty() || filename(&collection.slug, part, split) != path {
        return Ok(None);
    }
    let mut xml = format!(
        "{XML}\n<urlset xmlns=\"{NS}\" xmlns:image=\"http://www.google.com/schemas/sitemap-image/1.1\">\n"
    );
    for row in rows.iter().take(limit as usize) {
        let path = if Some(row.get::<u64, _>("id")) == home {
            "/".to_owned()
        } else {
            let Some(path) = collection
                .pattern
                .as_deref()
                .and_then(|pattern| entry_url(pattern, row.get("slug"), collection.slash))
            else {
                continue;
            };
            path
        };
        write!(
            xml,
            "<url><loc>{}</loc><lastmod>{}</lastmod>",
            web::escape(&format!("{base}{path}")),
            row.get::<&str, _>("lastmod")
        )
        .unwrap();
        if let Some(image) = row.get::<Option<&str>, _>("image")
            && image.starts_with("/uploads/")
            && base.len() + image.len() < 2048
            && !image.chars().any(char::is_control)
            && let escaped = web::escape(&format!("{base}{image}"))
            // Keep even 5,000 heavily escaped image URLs under the 50 MiB limit.
            && escaped.len() <= 8192
        {
            write!(
                xml,
                "<image:image><image:loc>{}</image:loc></image:image>",
                escaped
            )
            .unwrap();
        }
        xml.push_str("</url>\n");
    }
    xml.push_str("</urlset>\n");
    Ok(Some(xml))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use serde_json::json;
    use tower::ServiceExt;

    #[test]
    fn child_paths_are_unambiguous_and_bounded() {
        for (slug, part, split, file) in [
            ("city", 1, false, "/sitemap-city.xml"),
            ("companies", 1, true, "/sitemap-companies-1.xml"),
            ("companies", 2, true, "/sitemap-companies-2.xml"),
            ("events-2026", 1, false, "/sitemap-events-2026-1.xml"),
            ("company-news", 12, true, "/sitemap-company-news-12.xml"),
        ] {
            assert_eq!(filename(slug, part, split), file);
            assert_eq!(child(file), Some((slug, part)));
        }
        for file in [
            "/sitemap-.xml",
            "/sitemap-blog-0.xml",
            "/sitemap-blog-01.xml",
            "/sitemap-News.xml",
            "/sitemap-a/b.xml",
            "/sitemap-a-50001.xml",
            "/sitemap-posts.xml/",
        ] {
            assert!(!is_path(file), "{file}");
        }
        assert_eq!(page_size(&json!({})), 1000);
        assert_eq!(page_size(&json!({"sitemap_page_size": "0"})), 1000);
        assert_eq!(page_size(&json!({"sitemap_page_size": "50001"})), 1000);
        assert_eq!(page_size(&json!({"sitemap_page_size": "5000"})), 5000);
    }

    async fn get(app: &Router, domain: &str, path: &str, expected: StatusCode) -> String {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("host", domain)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{path}");
        if expected == StatusCode::OK && path.ends_with(".xml") {
            assert_eq!(
                response.headers()["content-type"],
                "application/xml; charset=utf-8"
            );
        }
        String::from_utf8(
            to_bytes(response.into_body(), 4_000_000)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    }

    #[tokio::test]
    #[ignore = "requires a dedicated MySQL database in TEST_DATABASE_URL"]
    async fn mysql_ord_seo_sitemap() {
        use crate::auth;
        use crate::db::sql;
        const OK: StatusCode = StatusCode::OK;
        const NOT_FOUND: StatusCode = StatusCode::NOT_FOUND;
        let pool = MySqlPool::connect(&std::env::var("TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        auth::initialize(&pool).await.unwrap();
        let token = &auth::new_token()[..16];
        let domain = format!("maps-{token}.example.com");
        let owner = sqlx::query(&sql("INSERT INTO users (email, username, password_hash, registered_at) VALUES (?, ?, 'unused', UTC_TIMESTAMP())"))
            .bind(format!("{token}@example.com")).bind(token).execute(&pool).await.unwrap().last_insert_id();
        let mut sites = vec![];
        for host in [&domain, &format!("other-{domain}")] {
            let id = sqlx::query(&sql("INSERT INTO workspaces (owner_id, domain, site_title, timezone, site_language, created_at) VALUES (?, ?, 'Sitemaps', 'UTC', 'nl', UTC_TIMESTAMP())"))
                .bind(owner).bind(host).execute(&pool).await.unwrap().last_insert_id();
            sites.push(id);
        }
        let site = sites[0];
        let mut types = vec![];
        for (workspace, slug, pattern) in [
            (site, "companies", Some("/bedrijf/{slug}")),
            (site, "pages", Some("/{slug}")),
            (site, "hidden", Some("/hidden/{slug}")),
            (site, "private", None),
            (sites[1], "companies", Some("/other/{slug}")),
        ] {
            let id = sqlx::query(&sql("INSERT INTO content_types (workspace_id, name, slug, description, permalink_pattern, permalink_slash, created_at) VALUES (?, ?, ?, '', ?, 1, UTC_TIMESTAMP())"))
                .bind(workspace).bind(slug).bind(slug).bind(pattern).execute(&pool).await.unwrap().last_insert_id();
            types.push(id);
        }
        for start in (1..=10001).step_by(500) {
            let mut query = sqlx::QueryBuilder::<sqlx::MySql>::new(sql(
                "INSERT INTO content_entries (content_type_id, title, slug, status, data, created_at, updated_at) ",
            ));
            query.push_values(start..=(start + 499).min(10001), |mut values, n| {
                values
                    .push_bind(types[0])
                    .push_bind("Company")
                    .push_bind(format!("company-{n}"))
                    .push_bind("published")
                    .push_bind("{}")
                    .push_bind("2025-01-01 00:00:00")
                    .push_bind(if n == 10001 {
                        "2026-02-01 12:34:56"
                    } else {
                        "2025-01-01 00:00:00"
                    });
            });
            query.build().execute(&pool).await.unwrap();
        }
        for (i, slug, status) in [
            (0, "draft", "draft"),
            (0, "trash", "trash"),
            (2, "excluded", "published"),
            (3, "private", "published"),
            (4, "other", "published"),
            (1, "contact", "published"),
            (1, "home", "published"),
        ] {
            let id = sqlx::query(&sql("INSERT INTO content_entries (content_type_id, title, slug, status, data, created_at, updated_at) VALUES (?, ?, ?, ?, ?, UTC_TIMESTAMP(), UTC_TIMESTAMP())"))
                .bind(types[i]).bind(slug).bind(slug).bind(status)
                .bind(json!({"photo":"/uploads/key/test.jpg?a=1&b=2"}).to_string())
                .execute(&pool).await.unwrap().last_insert_id();
            if slug == "home" {
                sqlx::query(&sql(
                    "UPDATE workspaces SET homepage_entry_id = ? WHERE id = ?",
                ))
                .bind(id)
                .bind(site)
                .execute(&pool)
                .await
                .unwrap();
            }
        }
        let app = auth::router(pool.clone(), false).await.unwrap();
        get(&app, &domain, "/sitemap.xml", NOT_FOUND).await;
        let mut settings = json!({"sitemap_enabled":"true", "robots_enabled":"true",
            "sitemap_collections":format!("{},{},{}",types[0],types[1],types[3])});
        sqlx::query(&sql("INSERT INTO workspace_plugins (workspace_id, plugin_id, active, settings) VALUES (?, 'ord-seo', 1, ?)"))
            .bind(site).bind(settings.to_string()).execute(&pool).await.unwrap();
        let index = get(&app, &domain, "/sitemap.xml", OK).await;
        assert!(index.contains("<sitemapindex "));
        assert_eq!(index.matches("<sitemap>").count(), 12);
        assert!(index.contains(&format!("https://{domain}/sitemap-pages.xml</loc>")));
        assert!(
            index
                .contains("/sitemap-companies-11.xml</loc><lastmod>2026-02-01T12:34:56Z</lastmod>")
        );
        assert!(
            index.contains("/sitemap-companies-1.xml</loc><lastmod>2025-01-01T00:00:00Z</lastmod>")
        );
        assert_eq!(
            index,
            get(&app, &domain, &format!("/sites/{site}/sitemap.xml"), OK).await
        );
        assert!(
            get(&app, &domain, "/robots.txt", OK)
                .await
                .contains(&format!("https://{domain}/sitemap.xml"))
        );
        let pages = get(&app, &domain, "/sitemap-pages.xml", OK).await;
        assert!(pages.contains(&format!("<loc>https://{domain}/</loc>")));
        assert!(pages.contains(&format!("<loc>https://{domain}/contact/</loc>")));
        assert!(pages.contains("/uploads/key/test.jpg?a=1&amp;b=2</image:loc>"));
        assert!(!pages.contains("/home/"));
        let mut links = std::collections::HashSet::new();
        for part in 1..=11 {
            let file = get(&app, &domain, &format!("/sitemap-companies-{part}.xml"), OK).await;
            assert_eq!(
                file.matches("<url>").count(),
                if part == 11 { 1 } else { 1000 }
            );
            for url in file.split("<loc>").skip(1) {
                let url = url.split_once("</loc>").unwrap().0;
                assert!(links.insert(url.to_owned()));
            }
        }
        assert_eq!(links.len(), 10001);
        assert!(
            (1..=10001).all(|n| links.contains(&format!("https://{domain}/bedrijf/company-{n}/")))
        );
        for file in [
            "hidden",
            "private",
            "unknown",
            "pages-1",
            "companies",
            "companies-12",
            "companies-0",
        ] {
            get(&app, &domain, &format!("/sitemap-{file}.xml"), NOT_FOUND).await;
        }
        let update = sql(
            "UPDATE workspace_plugins SET settings = ? WHERE plugin_id='ord-seo' AND workspace_id=?",
        );
        settings["sitemap_page_size"] = json!("100");
        sqlx::query(&update)
            .bind(settings.to_string())
            .bind(site)
            .execute(&pool)
            .await
            .unwrap();
        let tail = get(
            &app,
            &domain,
            &format!("/sites/{site}/sitemap-companies-101.xml"),
            OK,
        )
        .await;
        assert!(tail.contains("/bedrijf/company-10001/"));
        sqlx::query(&sql("UPDATE workspaces SET noindex = 1 WHERE id = ?"))
            .bind(site)
            .execute(&pool)
            .await
            .unwrap();
        get(&app, &domain, "/sitemap.xml", NOT_FOUND).await;
        get(&app, &domain, "/sitemap-pages.xml", NOT_FOUND).await;
        assert!(
            !get(&app, &domain, "/robots.txt", OK)
                .await
                .contains("sitemap.xml")
        );
        sqlx::query(&sql("UPDATE workspaces SET noindex = 0 WHERE id = ?"))
            .bind(site)
            .execute(&pool)
            .await
            .unwrap();
        settings["sitemap_collections"] = json!("");
        sqlx::query(&update)
            .bind(settings.to_string())
            .bind(site)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            !get(&app, &domain, "/sitemap.xml", OK)
                .await
                .contains("<loc>")
        );
        get(&app, &domain, "/sitemap-pages.xml", NOT_FOUND).await;
        settings["sitemap_enabled"] = json!("false");
        sqlx::query(&update)
            .bind(settings.to_string())
            .bind(site)
            .execute(&pool)
            .await
            .unwrap();
        get(&app, &domain, "/sitemap.xml", NOT_FOUND).await;
        get(&app, &domain, "/sitemap-companies-1.xml", NOT_FOUND).await;
    }
}
