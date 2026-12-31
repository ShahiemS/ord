use super::*;
use sha2::{Digest, Sha256};

pub(super) const MISSING: &str = "m.mime_type LIKE 'image/%' AND TRIM(m.alt_text) = ''";

fn selection(values: &Values, prefix: &str) -> Result<Vec<u64>, Response> {
    let mut ids = Vec::new();
    for key in values.keys().filter(|k| k.starts_with(prefix)) {
        let id = key[prefix.len()..]
            .parse::<u64>()
            .ok()
            .filter(|id| *id != 0 && key == &format!("{prefix}{id}"))
            .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "Invalid image selection."))?;
        ids.push(id);
    }
    if ids.is_empty() || ids.len() > PAGE_SIZE as usize {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Select images from one page.",
        ));
    }
    ids.sort_unstable();
    Ok(ids)
}

fn changed() -> Response {
    failure(
        StatusCode::CONFLICT,
        "An image changed, already has alt text or is unavailable. Refresh the missing alt text list and try again. Nothing was saved.",
    )
}

pub(super) async fn preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let ids = selection(&values, "media_")?;
    let language: String = database(
        sqlx::query_scalar(&crate::db::sql(
            "SELECT site_language FROM workspaces WHERE id = ? AND owner_id = ?",
        ))
        .bind(ctx.workspace_id)
        .bind(ctx.user.id)
        .fetch_one(&state.pool)
        .await,
    )?;
    let mut images = Vec::new();
    let mut files = Vec::new();
    let query = crate::db::sql(&format!(
        "SELECT m.id, m.filename, CAST(m.public_key AS CHAR CHARACTER SET utf8mb4) AS public_key, m.thumbnail FROM media_assets m JOIN workspaces w ON w.id = m.workspace_id WHERE m.id = ? AND m.workspace_id = ? AND w.owner_id = ? AND {MISSING} AND m.thumbnail IS NOT NULL"
    ));
    for id in ids {
        let row = database(
            sqlx::query(&query)
                .bind(id)
                .bind(ctx.workspace_id)
                .bind(ctx.user.id)
                .fetch_optional(&state.pool)
                .await,
        )?
        .ok_or_else(changed)?;
        let png: Vec<u8> = row.get("thumbnail");
        let digest = format!("{:x}", Sha256::digest(&png));
        files.push((
            id,
            web::escape(row.get("filename")),
            web::escape(row.get("public_key")),
            digest,
        ));
        images.push(png);
    }
    let suggestions =
        super::super::plugins::suggest_alt_texts(&state.pool, ctx.workspace_id, &language, &images)
            .await?;
    let mut cards = String::new();
    for ((id, name, key, digest), text) in files.into_iter().zip(suggestions) {
        let text = web::escape(&text);
        cards.push_str(&format!(r#"<div class="mb-4 flex flex-wrap items-center gap-4 rounded-lg border border-slate-200 bg-white p-4">
            <img src="/uploads/{key}/thumbnail" alt="" width="160" class="rounded-md">
            <div class="min-w-0 flex-1"><label for="alt-{id}" class="block truncate font-semibold">{name}</label>
            <input type="hidden" name="version_{id}" value="{digest}">
            <textarea id="alt-{id}" name="alt_{id}" maxlength="500" rows="3" dir="auto" class="content-textarea w-full">{text}</textarea></div></div>"#));
    }
    let body = format!(
        r#"<section class="w-full"><h1>Review alt text</h1>
        <p class="mb-5 text-sm text-slate-500">Ord AI used your site language ({}). Check each description before saving. Clear a field to skip that image.</p>
        <form method="post" action="/ord-manage/media/alt/save">{}{cards}
        <div class="flex items-center gap-4"><button class="rounded-md bg-brand px-4 py-3 font-semibold text-white hover:bg-brand-dark" type="submit">Save alt text</button>
        <a href="/ord-manage/media?filter=missing-alt">Cancel</a></div></form></section>"#,
        web::escape(&language),
        hidden(&ctx)
    );
    Ok(page(&state, &ctx, "Review alt text", &body).await)
}

pub(super) async fn save(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let ids = selection(&values, "alt_")?;
    let mut tx = database(state.pool.begin().await)?;
    let mut count = 0;
    let query = crate::db::sql(&format!(
        "UPDATE media_assets m JOIN workspaces w ON w.id = m.workspace_id SET m.alt_text = ?, m.updated_at = UTC_TIMESTAMP() WHERE m.id = ? AND m.workspace_id = ? AND w.owner_id = ? AND {MISSING} AND SHA2(m.thumbnail, 256) = ?"
    ));
    for id in ids {
        let alt = value(&values, &format!("alt_{id}")).trim();
        if alt.is_empty() {
            continue;
        }
        if !valid_alt(alt) {
            return Err(failure(
                StatusCode::BAD_REQUEST,
                "Use a single line of up to 500 characters per image.",
            ));
        }
        let version = value(&values, &format!("version_{id}"));
        let result = database(
            sqlx::query(&query)
                .bind(alt)
                .bind(id)
                .bind(ctx.workspace_id)
                .bind(ctx.user.id)
                .bind(version)
                .execute(&mut *tx)
                .await,
        )?;
        if result.rows_affected() != 1 {
            return Err(changed());
        }
        count += 1;
    }
    database(tx.commit().await)?;
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/media?filter=missing-alt&saved_alt={count}"),
    ))
}
