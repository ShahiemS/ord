use super::{AppState, permalinks, plugins, web};
use axum::{
    extract::{Request, State},
    http::{Method, StatusCode, Uri},
    middleware::Next,
    response::Response,
};
use sha2::{Digest, Sha256};
use sqlx::{MySqlPool, Row};
use std::time::Duration;

const MAX_PATHS: i64 = 1000;

pub(super) async fn initialize(pool: &MySqlPool) -> Result<(), sqlx::Error> {
    sqlx::query(&crate::db::sql(
        "CREATE TABLE IF NOT EXISTS plugin_not_found (
            workspace_id BIGINT UNSIGNED NOT NULL,
            plugin_id VARCHAR(64) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
            path_hash BINARY(32) NOT NULL,
            path VARCHAR(2048) NOT NULL,
            hits BIGINT UNSIGNED NOT NULL DEFAULT 1,
            first_seen DATETIME NOT NULL,
            last_seen DATETIME NOT NULL,
            PRIMARY KEY (workspace_id, plugin_id, path_hash),
            INDEX recent_paths (workspace_id, plugin_id, last_seen),
            FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
        ) ENGINE=InnoDB",
    ))
    .execute(pool)
    .await?;
    Ok(())
}

fn target(method: &Method, uri: &Uri) -> Option<(Option<u64>, String)> {
    if !matches!(*method, Method::GET | Method::HEAD) {
        return None;
    }
    let mut path = uri.path();
    if path.len() > 2048 || path.starts_with("//") {
        return None;
    }
    let workspace = if let Some(preview) = path.strip_prefix("/sites/") {
        let (id, rest) = preview.split_once('/').unwrap_or((preview, ""));
        let prefix_len = 7 + id.len();
        let id = id.parse::<u64>().ok().filter(|id| *id > 0)?;
        path = if rest.is_empty() {
            "/"
        } else {
            &path[prefix_len..]
        };
        Some(id)
    } else {
        None
    };
    if path.starts_with("//")
        || ["/ord-manage", "/assets", "/plugins", "/health"]
            .iter()
            .any(|prefix| path == *prefix || path.starts_with(&format!("{prefix}/")))
    {
        return None;
    }
    Some((workspace, path.to_owned()))
}

async fn workspace(pool: &MySqlPool, preview: Option<u64>, host: Option<&str>) -> Option<u64> {
    if let Some(id) = preview {
        return sqlx::query_scalar(&crate::db::sql("SELECT id FROM workspaces WHERE id = ?"))
            .bind(id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
    }
    let host = host?;
    let ids = sqlx::query_scalar::<_, u64>(&crate::db::sql(
        "SELECT id FROM workspaces WHERE domain = ? LIMIT 2",
    ))
    .bind(host)
    .fetch_all(pool)
    .await
    .ok()?;
    match ids.as_slice() {
        [id] => Some(*id),
        [] if matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]") => {
            let ids =
                sqlx::query_scalar::<_, u64>(&crate::db::sql("SELECT id FROM workspaces LIMIT 2"))
                    .fetch_all(pool)
                    .await
                    .ok()?;
            (ids.len() == 1).then(|| ids[0])
        }
        _ => None,
    }
}

async fn record(
    pool: &MySqlPool,
    workspace_id: u64,
    plugin_id: &str,
    path: &str,
) -> Result<(), sqlx::Error> {
    let hash = Sha256::digest(path.as_bytes()).to_vec();
    let mut tx = pool.begin().await?;
    // Serialize new-path admission per workspace so concurrent scans cannot exceed the cap.
    let exists = sqlx::query_scalar::<_, u64>(&crate::db::sql(
        "SELECT id FROM workspaces WHERE id = ? FOR UPDATE",
    ))
    .bind(workspace_id)
    .fetch_optional(&mut *tx)
    .await?;
    if exists.is_none() {
        return Ok(());
    }
    let updated = sqlx::query(&crate::db::sql(
        "UPDATE plugin_not_found SET hits = hits + 1, last_seen = UTC_TIMESTAMP() WHERE workspace_id = ? AND plugin_id = ? AND path_hash = ?",
    ))
    .bind(workspace_id)
    .bind(plugin_id)
    .bind(&hash)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() == 0 {
        let count = sqlx::query_scalar::<_, i64>(&crate::db::sql(
            "SELECT COUNT(*) FROM plugin_not_found WHERE workspace_id = ? AND plugin_id = ?",
        ))
        .bind(workspace_id)
        .bind(plugin_id)
        .fetch_one(&mut *tx)
        .await?;
        if count < MAX_PATHS {
            sqlx::query(&crate::db::sql(
                "INSERT INTO plugin_not_found (workspace_id, plugin_id, path_hash, path, hits, first_seen, last_seen) VALUES (?, ?, ?, ?, 1, UTC_TIMESTAMP(), UTC_TIMESTAMP())",
            ))
            .bind(workspace_id)
            .bind(plugin_id)
            .bind(hash)
            .bind(path)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await
}

pub(super) async fn monitor(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let target = target(request.method(), request.uri());
    let host = permalinks::host(request.headers(), request.uri());
    let response = next.run(request).await;
    if response.status() == StatusCode::NOT_FOUND
        && let Some((preview, path)) = target
    {
        let operation = async {
            if let Some(workspace_id) = workspace(&state.pool, preview, host.as_deref()).await {
                let data = serde_json::json!({"path": path});
                for plugin in plugins::not_found_monitors(&state.pool, workspace_id, &data).await {
                    record(&state.pool, workspace_id, &plugin, &path).await?;
                }
            }
            Ok::<_, sqlx::Error>(())
        };
        // Diagnostics must not change the original 404 or hold up its response indefinitely.
        match tokio::time::timeout(Duration::from_millis(500), operation).await {
            Ok(Ok(())) => {}
            _ => eprintln!("[404 monitor] Recording unavailable; original response preserved"),
        }
    }
    response
}

struct Entry {
    path: String,
    hits: u64,
    first_seen: String,
    last_seen: String,
}

fn render(entries: &[Entry], paths: i64, hits: u64, notice: &str, actions: &str) -> String {
    let notice = if notice.is_empty() {
        String::new()
    } else {
        format!(
            r#"<p class="monitor-notice" role="status">{}</p>"#,
            web::escape(notice)
        )
    };
    let stats = format!(
        r#"<div class="monitor-stats"><div><strong>{paths}</strong><span>Missing URLs</span></div><div><strong>{hits}</strong><span>Total 404 hits</span></div></div>"#
    );
    if entries.is_empty() {
        return format!(
            r#"{notice}{stats}<div class="monitor-empty"><strong>No 404s recorded yet</strong><p>Enable the monitor, save, then visit a missing public URL. Earlier requests are not imported.</p></div>"#
        );
    }
    let rows = entries
        .iter()
        .map(|entry| {
            format!(
                r#"<tr><td><code>{}</code></td><td>{}</td><td><time datetime="{}">{}</time></td><td><time datetime="{}">{}</time></td></tr>"#,
                web::escape(&entry.path),
                entry.hits,
                web::escape(&entry.first_seen),
                web::escape(&entry.first_seen.replace('T', " ").replace('Z', "")),
                web::escape(&entry.last_seen),
                web::escape(&entry.last_seen.replace('T', " ").replace('Z', "")),
            )
        })
        .collect::<String>();
    let limit = if paths >= MAX_PATHS {
        " Storage limit reached: existing URLs still count hits, but new URLs are not added."
    } else {
        ""
    };
    format!(
        r#"{notice}{stats}<p class="field-hint">Latest {} of {paths} URLs. Times are UTC.{limit}</p>{actions}<div class="monitor-table-wrap" tabindex="0" role="region" aria-label="Recorded 404 requests"><table class="monitor-table"><caption class="sr-only">Missing public URLs</caption><thead><tr><th scope="col">Missing URL</th><th scope="col">Hits</th><th scope="col">First seen</th><th scope="col">Last seen</th></tr></thead><tbody>{rows}</tbody></table></div>"#,
        entries.len()
    )
}

pub(super) async fn clear(
    pool: &MySqlPool,
    workspace_id: u64,
    plugin_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(&crate::db::sql(
        "DELETE FROM plugin_not_found WHERE workspace_id = ? AND plugin_id = ?",
    ))
    .bind(workspace_id)
    .bind(plugin_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub(super) async fn overview(
    pool: &MySqlPool,
    workspace_id: u64,
    plugin_id: &str,
    notice: &str,
    actions: &str,
) -> Result<String, sqlx::Error> {
    let totals = sqlx::query(&crate::db::sql(
        "SELECT COUNT(*) AS paths, CAST(COALESCE(SUM(hits), 0) AS UNSIGNED) AS hits FROM plugin_not_found WHERE workspace_id = ? AND plugin_id = ?",
    ))
    .bind(workspace_id)
    .bind(plugin_id)
    .fetch_one(pool)
    .await?;
    let rows = sqlx::query(&crate::db::sql(
        "SELECT path, hits, DATE_FORMAT(first_seen, '%Y-%m-%dT%H:%i:%sZ') AS first_seen, DATE_FORMAT(last_seen, '%Y-%m-%dT%H:%i:%sZ') AS last_seen FROM plugin_not_found WHERE workspace_id = ? AND plugin_id = ? ORDER BY last_seen DESC, path_hash LIMIT 100",
    ))
    .bind(workspace_id)
    .bind(plugin_id)
    .fetch_all(pool)
    .await?;
    let entries = rows
        .iter()
        .map(|row| Entry {
            path: row.get("path"),
            hits: row.get("hits"),
            first_seen: row.get("first_seen"),
            last_seen: row.get("last_seen"),
        })
        .collect::<Vec<_>>();
    Ok(render(
        &entries,
        totals.get("paths"),
        totals.get("hits"),
        notice,
        if entries.is_empty() { "" } else { actions },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_only_public_get_and_head_paths_without_queries() {
        assert_eq!(
            target(&Method::GET, &"/missing?token=private".parse().unwrap()),
            Some((None, "/missing".into()))
        );
        assert_eq!(
            target(
                &Method::HEAD,
                &"/sites/42/missing.png?key=secret".parse().unwrap()
            ),
            Some((Some(42), "/missing.png".into()))
        );
        assert_eq!(
            target(&Method::GET, &"/sites/42".parse().unwrap()),
            Some((Some(42), "/".into()))
        );
        assert_eq!(
            target(&Method::GET, &"/sites/0042/missing".parse().unwrap()),
            Some((Some(42), "/missing".into()))
        );
        for path in [
            "/ord-manage/missing",
            "/assets/missing.js",
            "/plugins/missing",
            "/sites/no/page",
            "/sites/0/page",
            "/sites/42/ord-manage/missing",
            "/sites/42//outside",
        ] {
            assert_eq!(target(&Method::GET, &path.parse().unwrap()), None);
        }
        assert_eq!(target(&Method::POST, &"/missing".parse().unwrap()), None);
        let long = format!("/{}", "a".repeat(2048));
        assert_eq!(target(&Method::GET, &long.parse().unwrap()), None);
    }

    #[test]
    fn display_escapes_paths_and_reports_the_storage_limit() {
        let entries = [Entry {
            path: "/<script>alert(1)</script>".into(),
            hits: 3,
            first_seen: "2026-01-01T10:00:00Z".into(),
            last_seen: "2026-01-02T11:00:00Z".into(),
        }];
        let html = render(
            &entries,
            MAX_PATHS,
            1002,
            "Log cleared",
            r#"<form>Clear log</form>"#,
        );
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains("Storage limit reached"));
        assert!(html.contains("Log cleared"));
        assert!(html.contains("Clear log"));
        assert!(render(&[], 0, 0, "", "<button>hidden</button>").contains("No 404s recorded yet"));
        assert!(!render(&[], 0, 0, "", "<button>hidden</button>").contains("hidden"));
    }
}
