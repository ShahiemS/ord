mod alt;
mod avif;
mod preview;
use super::{AppState, User, web, workspaces};
use axum::{
    Form, Json, Router,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State, multipart::Field},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use image::{ImageDecoder, ImageFormat, ImageReader, Limits};
use serde::Serialize;
use sqlx::{MySql, MySqlPool, Row, Transaction, mysql::MySqlRow};
use std::{
    collections::{HashMap, HashSet},
    io::Cursor,
};
use tokio::sync::Semaphore;

pub(super) const MAX_FILE: usize = 10 * 1024 * 1024;
const MAX_FILES: usize = 20;
const MAX_BATCH: usize = 50 * 1024 * 1024;
const MAX_ACCOUNT: u64 = 250 * 1024 * 1024;
const PAGE_SIZE: u64 = 24;
pub(super) const ACCEPT: &str = ".png,.jpg,.jpeg,.webp,.gif,.pdf,.txt,.csv,.zip,.docx,.xlsx,.pptx";
const AVIF_OPTION: &str = r#"<label class="mt-5 flex cursor-pointer items-center gap-2 text-sm font-semibold"><input type="checkbox" class="size-4 accent-brand" name="avif" value="1">Convert to AVIF</label><p class="mt-2 text-xs text-slate-500">Stores still JPEG, PNG and WebP images as compressed AVIF files. Keep your originals for editing. Animations and other files stay unchanged.</p>"#;
const METADATA: &str = "SELECT m.id, CAST(m.public_key AS CHAR CHARACTER SET utf8mb4) AS public_key, m.filename, m.original_name, m.mime_type, m.byte_size, m.width, m.height, m.alt_text FROM media_assets m JOIN workspaces w ON w.id = m.workspace_id";

/// True for assets whose `/uploads/{key}/` URL prefix does not appear in any
/// workspace content: entries (all statuses — Trash restores would break),
/// site fields, menus, plugin settings and business import batches. The key
/// prefix is checked rather than the filename so renamed files stay "used"
/// through their `media_filenames` aliases.
const UNUSED: &str = "NOT EXISTS (SELECT 1 FROM content_entries e JOIN content_types t ON t.id = e.content_type_id WHERE t.workspace_id = m.workspace_id AND LOCATE(CONCAT('/uploads/', m.public_key, '/'), CAST(e.data AS CHAR)) > 0) AND NOT EXISTS (SELECT 1 FROM site_fields s WHERE s.workspace_id = m.workspace_id AND LOCATE(CONCAT('/uploads/', m.public_key, '/'), s.field_value) > 0) AND NOT EXISTS (SELECT 1 FROM menus n WHERE n.workspace_id = m.workspace_id AND LOCATE(CONCAT('/uploads/', m.public_key, '/'), n.items) > 0) AND NOT EXISTS (SELECT 1 FROM business_import_batches b WHERE b.workspace_id = m.workspace_id AND LOCATE(CONCAT('/uploads/', m.public_key, '/'), CAST(b.payload AS CHAR)) > 0) AND NOT EXISTS (SELECT 1 FROM workspace_plugins p WHERE p.workspace_id = m.workspace_id AND LOCATE(CONCAT('/uploads/', m.public_key, '/'), CAST(p.settings AS CHAR)) > 0)";
static IMAGE_JOBS: Semaphore = Semaphore::const_new(2);
type Values = HashMap<String, String>;
type PageResult = Result<Response, Response>;
type UploadFile = (String, Vec<u8>);

pub(super) async fn initialize(pool: &MySqlPool) -> Result<(), sqlx::Error> {
    sqlx::query(&crate::db::sql(
        "CREATE TABLE IF NOT EXISTS media_assets (
        id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
        workspace_id BIGINT UNSIGNED NOT NULL,
        public_key CHAR(64) CHARACTER SET ascii COLLATE ascii_bin NOT NULL UNIQUE,
        filename VARCHAR(180) CHARACTER SET ascii NOT NULL,
        original_name VARCHAR(180) CHARACTER SET utf8mb4 NOT NULL,
        mime_type VARCHAR(100) CHARACTER SET ascii NOT NULL,
        byte_size BIGINT UNSIGNED NOT NULL,
        width INT UNSIGNED NULL,
        height INT UNSIGNED NULL,
        alt_text VARCHAR(500) CHARACTER SET utf8mb4 NOT NULL DEFAULT '',
        data MEDIUMBLOB NOT NULL,
        thumbnail MEDIUMBLOB NULL,
        created_at DATETIME NOT NULL,
        updated_at DATETIME NOT NULL,
        INDEX workspace_created (workspace_id, created_at, id),
        FOREIGN KEY (workspace_id) REFERENCES workspaces(id) ON DELETE CASCADE
    ) ENGINE=InnoDB",
    ))
    .execute(pool)
    .await?;
    sqlx::query(&crate::db::sql(
        "CREATE TABLE IF NOT EXISTS media_filenames (
        media_id BIGINT UNSIGNED NOT NULL,
        filename VARCHAR(180) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
        PRIMARY KEY (media_id, filename),
        FOREIGN KEY (media_id) REFERENCES media_assets(id) ON DELETE CASCADE
    ) ENGINE=InnoDB",
    ))
    .execute(pool)
    .await?;
    preview::initialize(pool).await
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/ord-manage/media", get(library))
        .route("/ord-manage/media/picker", get(picker))
        .route(
            "/ord-manage/media/upload",
            post(upload).layer(DefaultBodyLimit::max(MAX_BATCH + 131072)),
        )
        .route(
            "/ord-manage/media/{id}",
            get(detail)
                .post(update_details)
                .layer(DefaultBodyLimit::max(16384)),
        )
        .route(
            "/ord-manage/media/{id}/replace",
            post(replace_image).layer(DefaultBodyLimit::max(MAX_FILE + 16384)),
        )
        .route(
            "/ord-manage/media/alt/preview",
            post(alt::preview).layer(DefaultBodyLimit::max(16384)),
        )
        .route(
            "/ord-manage/media/alt/save",
            post(alt::save).layer(DefaultBodyLimit::max(160000)),
        )
        .route(
            "/ord-manage/media/{id}/avif",
            post(avif::convert).layer(DefaultBodyLimit::max(16384)),
        )
        .route("/ord-manage/media/delete", post(bulk_delete))
        .route(
            "/ord-manage/media/{id}/delete",
            get(confirm_delete).post(delete),
        )
        .route("/uploads/{key}/thumbnail", get(preview::thumbnail))
        .route("/uploads/{key}/preview/{width}", get(preview::resized))
        .route("/uploads/{key}/{filename}", get(download))
}

struct Context {
    user: User,
    workspace_id: u64,
    csrf: String,
}

async fn context(state: &AppState, headers: &HeaderMap) -> Result<Context, Response> {
    let user = match super::me(State(state.clone()), headers.clone()).await {
        Ok(Json(user)) => user,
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
    (status, Html(web::document("Media", "workspace-page", &format!(
        r#"<main><section class="mx-auto w-full rounded-xl border border-slate-200 bg-white p-8"><h1>Media</h1><p class="my-5 text-red-700" role="alert">{message}</p><a href="/ord-manage/media">Back to media</a></section></main>"#
    )))).into_response()
}

fn database<T>(result: Result<T, sqlx::Error>) -> Result<T, Response> {
    result.map_err(|_| {
        failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not load or save media. Please try again.",
        )
    })
}

fn value<'a>(values: &'a Values, key: &str) -> &'a str {
    values.get(key).map(String::as_str).unwrap_or_default()
}

fn verify(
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

fn hidden(ctx: &Context) -> String {
    format!(
        r#"<input type="hidden" name="csrf" value="{}"><input type="hidden" name="workspace_id" value="{}">"#,
        ctx.csrf, ctx.workspace_id
    )
}

async fn page(state: &AppState, ctx: &Context, title: &str, body: &str) -> Response {
    let content = web::workspace_content(state, &ctx.user, &ctx.csrf, "Media", body).await;
    (
        [(
            header::SET_COOKIE,
            web::csrf_cookie(&ctx.csrf, state.secure_cookies),
        )],
        Html(web::document(title, "workspace-page", &content)),
    )
        .into_response()
}

fn valid_alt(alt: &str) -> bool {
    alt.chars().count() <= 500 && !alt.chars().any(char::is_control)
}

#[derive(Clone, Copy, PartialEq)]
enum Processing {
    Original,
    Compress,
    Avif,
}

impl Processing {
    fn from_form(values: &Values) -> Self {
        if value(values, "avif") == "1" {
            Self::Avif
        } else {
            Self::Original
        }
    }
}

struct Prepared {
    previews: Vec<(u32, Option<Vec<u8>>)>,
    filename: String,
    mime: &'static str,
    width: Option<u32>,
    height: Option<u32>,
    thumbnail: Option<Vec<u8>>,
    data: Vec<u8>,
}

fn clean_stem(stem: &str) -> String {
    let stem: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let stem = stem.trim_matches('-');
    if stem.is_empty() {
        "file".into()
    } else {
        stem.into()
    }
}

fn normalized_filename(name: &str) -> Result<String, &'static str> {
    if name.is_empty()
        || name.chars().count() > 180
        || name.chars().any(char::is_control)
        || name.contains(['/', '\\'])
    {
        return Err(
            "Choose a file with a name of 1-180 characters, without paths or control characters.",
        );
    }
    let (stem, extension) = name
        .rsplit_once('.')
        .ok_or("Choose a supported file type.")?;
    let extension = extension.to_ascii_lowercase();
    Ok(format!("{}.{}", clean_stem(stem), extension))
}

fn filename_matches_mime(name: &str, mime: &str) -> bool {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension)
        .unwrap_or_default();
    match mime {
        "image/png" => extension == "png",
        "image/jpeg" => matches!(extension, "jpg" | "jpeg"),
        "image/avif" => extension == "avif",
        "image/webp" => extension == "webp",
        "image/gif" => extension == "gif",
        "application/pdf" => extension == "pdf",
        "application/zip" => extension == "zip",
        "text/plain; charset=utf-8" => extension == "txt",
        "text/csv; charset=utf-8" => extension == "csv",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
            extension == "docx"
        }
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => extension == "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
            extension == "pptx"
        }
        _ => false,
    }
}

fn with_extension(name: &str, extension: &str) -> String {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let stem: String = stem.chars().take(179 - extension.len()).collect();
    format!("{stem}.{extension}")
}

fn prepare_upload(
    name: &str,
    data: Vec<u8>,
    processing: Processing,
) -> Result<Prepared, &'static str> {
    let filename = normalized_filename(name)?;
    if processing == Processing::Compress {
        if let Some(prepared) = compress_image(&filename, &data, MAX_FILE)? {
            if data.len() > MAX_FILE || prepared.data.len() < data.len() {
                return Ok(prepared);
            }
        } else if data.len() > MAX_FILE {
            return Err("The image could not be compressed to 10 MB or smaller.");
        }
    }
    if data.is_empty() || data.len() > MAX_FILE {
        return Err("Choose a non-empty file of 10 MB or smaller.");
    }
    let extension = filename
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_owned())
        .unwrap_or_default();
    let mut prepared = Prepared {
        previews: Vec::new(),
        filename,
        mime: "",
        width: None,
        height: None,
        thumbnail: None,
        data,
    };
    let image_format = match extension.as_str() {
        "png" => Some((ImageFormat::Png, "image/png")),
        "jpg" | "jpeg" => Some((ImageFormat::Jpeg, "image/jpeg")),
        "webp" => Some((ImageFormat::WebP, "image/webp")),
        "gif" => Some((ImageFormat::Gif, "image/gif")),
        _ => None,
    };
    if let Some((format, mime)) = image_format {
        if image::guess_format(&prepared.data).ok() != Some(format) {
            return Err("The image contents do not match its file extension.");
        }
        let mut reader = ImageReader::with_format(Cursor::new(&prepared.data), format);
        let mut limits = Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(8192);
        limits.max_alloc = Some(64 * 1024 * 1024);
        let convert =
            processing == Processing::Avif && avif::is_static(&prepared.data, format, &limits)?;
        reader.limits(limits.clone());
        let mut decoder = reader
            .into_decoder()
            .map_err(|_| "The image is invalid or too large to process.")?;
        let (width, height) = decoder.dimensions();
        if u64::from(width) * u64::from(height) > 16_000_000 {
            return Err("Images must be 16 megapixels or smaller.");
        }
        limits
            .reserve(decoder.total_bytes())
            .and_then(|_| decoder.set_limits(limits))
            .map_err(|_| "The image is too large to process.")?;
        let orientation = if convert {
            decoder.orientation().ok()
        } else {
            None
        };
        let mut image = image::DynamicImage::from_decoder(decoder)
            .map_err(|_| "The image is invalid or too large to process.")?;
        if let Some(orientation) = orientation {
            image.apply_orientation(orientation);
        }
        let mut thumbnail = Cursor::new(Vec::new());
        image
            .thumbnail(image.width().min(360), image.height().min(240))
            .write_to(&mut thumbnail, ImageFormat::Png)
            .map_err(|_| "Could not create an image thumbnail.")?;
        prepared.mime = mime;
        if convert {
            prepared.data = avif::encode(&image)?;
            prepared.previews = preview::prepare_avif(&image, prepared.data.len());
            prepared.mime = "image/avif";
            prepared.filename = with_extension(&prepared.filename, "avif");
        }
        prepared.width = Some(image.width());
        prepared.height = Some(image.height());
        prepared.thumbnail = Some(thumbnail.into_inner());
    } else {
        let zip = prepared.data.starts_with(b"PK\x03\x04")
            || prepared.data.starts_with(b"PK\x05\x06")
            || prepared.data.starts_with(b"PK\x07\x08");
        prepared.mime = match extension.as_str() {
            "pdf" if prepared.data.starts_with(b"%PDF-") => "application/pdf",
            "zip" if zip => "application/zip",
            "docx" if zip => {
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            }
            "xlsx" if zip => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "pptx" if zip => {
                "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            }
            "txt" | "csv"
                if std::str::from_utf8(&prepared.data).is_ok_and(|text| {
                    !text
                        .chars()
                        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
                }) =>
            {
                if extension == "csv" {
                    "text/csv; charset=utf-8"
                } else {
                    "text/plain; charset=utf-8"
                }
            }
            _ => {
                return Err(
                    "Supported files: PNG, JPEG, WebP, GIF, PDF, TXT, CSV, ZIP, DOCX, XLSX, and PPTX. The file contents must match its type.",
                );
            }
        };
    }
    Ok(prepared)
}

/// Re-encode a flat image as a downscaled JPEG until it fits `limit`. Returns
/// `None` for bytes that are not a PNG/JPEG/WebP image (a GIF would lose its
/// frames, so it is never compressed). Decode limits are wider than regular
/// uploads — the point of compressing is shrinking very large source photos.
fn compress_image(
    filename: &str,
    data: &[u8],
    limit: usize,
) -> Result<Option<Prepared>, &'static str> {
    let format = match image::guess_format(data) {
        Ok(format @ (ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)) => format,
        _ => return Ok(None),
    };
    let mut reader = ImageReader::with_format(Cursor::new(data), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|_| "The image is invalid or too large to compress.")?;
    // JPEG has no alpha channel — flatten transparency onto white.
    let rgb = if image.color().has_alpha() {
        let mut flat = image::RgbaImage::from_pixel(
            image.width(),
            image.height(),
            image::Rgba([255, 255, 255, 255]),
        );
        image::imageops::overlay(&mut flat, &image.to_rgba8(), 0, 0);
        image::DynamicImage::ImageRgba8(flat).to_rgb8()
    } else {
        image.to_rgb8()
    };
    for (scale, quality) in [
        (1.0f64, 82u8),
        (0.8, 80),
        (0.62, 78),
        (0.45, 75),
        (0.32, 72),
        (0.22, 70),
    ] {
        let candidate = if scale >= 1.0 {
            rgb.clone()
        } else {
            image::imageops::resize(
                &rgb,
                ((f64::from(rgb.width()) * scale).round() as u32).max(1),
                ((f64::from(rgb.height()) * scale).round() as u32).max(1),
                image::imageops::FilterType::Triangle,
            )
        };
        let mut encoded = Cursor::new(Vec::new());
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, quality)
            .encode_image(&candidate)
            .map_err(|_| "Could not compress the image.")?;
        if encoded.get_ref().len() <= limit {
            let (width, height) = candidate.dimensions();
            let thumb = image::DynamicImage::ImageRgb8(candidate)
                .thumbnail(width.min(360), height.min(240));
            let mut thumbnail = Cursor::new(Vec::new());
            thumb
                .write_to(&mut thumbnail, ImageFormat::Png)
                .map_err(|_| "Could not create an image thumbnail.")?;
            return Ok(Some(Prepared {
                previews: Vec::new(),
                filename: with_extension(filename, "jpg"),
                mime: "image/jpeg",
                width: Some(width),
                height: Some(height),
                thumbnail: Some(thumbnail.into_inner()),
                data: encoded.into_inner(),
            }));
        }
    }
    Ok(None)
}

async fn read_field(mut field: Field<'_>, limit: usize) -> Result<Vec<u8>, Response> {
    let mut bytes = Vec::new();
    while let Some(chunk) = field.chunk().await.map_err(|_| {
        failure(
            StatusCode::PAYLOAD_TOO_LARGE,
            "The upload is invalid or too large.",
        )
    })? {
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Each file must be 10 MB or smaller, with 50 MB total per upload. Text settings must be shorter.",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn read_upload_form(
    mut multipart: Multipart,
    max_files: usize,
    max_bytes: usize,
) -> Result<(Values, Vec<UploadFile>), Response> {
    let mut values = Values::new();
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    let mut total_bytes = 0;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| failure(StatusCode::BAD_REQUEST, "Invalid upload form."))?
    {
        let name = field.name().unwrap_or_default().to_owned();
        if !["csrf", "workspace_id", "alt_text", "file", "avif"].contains(&name.as_str())
            || (name != "file" && !seen.insert(name.clone()))
        {
            return Err(failure(
                StatusCode::BAD_REQUEST,
                "The form contains unknown or duplicate fields.",
            ));
        }
        if name == "file" {
            if files.len() == max_files {
                return Err(failure(
                    StatusCode::BAD_REQUEST,
                    &format!("Choose up to {max_files} files at a time."),
                ));
            }
            let filename = field.file_name().unwrap_or_default();
            if filename.chars().take(181).count() > 180 {
                return Err(failure(
                    StatusCode::BAD_REQUEST,
                    "File names must be 180 characters or fewer.",
                ));
            }
            let filename = filename.to_owned();
            let bytes = read_field(field, MAX_FILE.min(max_bytes - total_bytes)).await?;
            total_bytes += bytes.len();
            files.push((filename, bytes));
        } else {
            let bytes = read_field(field, 4096).await?;
            values.insert(
                name,
                String::from_utf8(bytes).map_err(|_| {
                    failure(
                        StatusCode::BAD_REQUEST,
                        "Media settings must be valid text.",
                    )
                })?,
            );
        }
    }
    if files.is_empty() {
        return Err(failure(StatusCode::BAD_REQUEST, "Choose files to upload."));
    }
    Ok((values, files))
}

async fn process_upload(
    name: String,
    bytes: Vec<u8>,
    processing: Processing,
    htmx: bool,
) -> Result<Prepared, Response> {
    let fail = |status: StatusCode, message: &str| {
        if htmx {
            web::error_fragment(status, message)
        } else {
            failure(status, message)
        }
    };
    let permit = IMAGE_JOBS.acquire().await.map_err(|_| {
        fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "Please try uploading again.",
        )
    })?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        prepare_upload(&name, bytes, processing).map_err(|message| format!("{name}: {message}"))
    })
    .await
    .map_err(|_| {
        fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not process the file.",
        )
    })?
    .map_err(|message| fail(StatusCode::BAD_REQUEST, &message))
}

#[derive(Serialize)]
struct UploadedAsset {
    url: String,
    name: String,
    mime_type: &'static str,
}

fn accepts_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|part| part.split(';').next().unwrap_or_default().trim() == "application/json")
        })
}

fn upload_response(headers: &HeaderMap, assets: Vec<UploadedAsset>) -> Response {
    if accepts_json(headers) {
        (
            StatusCode::CREATED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(serde_json::json!({ "assets": assets })),
        )
            .into_response()
    } else {
        web::redirect(
            headers,
            &format!("/ord-manage/media?uploaded={}", assets.len()),
        )
    }
}

async fn upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    multipart: Multipart,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let (values, files) = read_upload_form(multipart, MAX_FILES, MAX_BATCH).await?;
    verify(&state, &headers, &ctx, &values)?;
    let alt = value(&values, "alt_text").trim();
    if !valid_alt(alt) {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Alt text must be 500 characters or fewer, without control characters.",
        ));
    }
    let mut batch = Vec::with_capacity(files.len());
    for (original_name, bytes) in files {
        let prepared = process_upload(
            original_name.clone(),
            bytes,
            Processing::from_form(&values),
            web::is_htmx(&headers),
        )
        .await?;
        let original_name = if prepared.mime == "image/avif" {
            with_extension(&original_name, "avif")
        } else {
            original_name
        };
        batch.push((original_name, prepared));
    }
    let mut uploaded = Vec::with_capacity(batch.len());
    let mut tx = database(state.pool.begin().await)?;
    database(
        sqlx::query(&crate::db::sql(
            "SELECT id FROM users WHERE id = ? FOR UPDATE",
        ))
        .bind(ctx.user.id)
        .fetch_one(&mut *tx)
        .await,
    )?;
    let used: u64 = database(sqlx::query_scalar(&crate::db::sql("SELECT CAST(COALESCE(SUM(m.byte_size + COALESCE(OCTET_LENGTH(m.thumbnail), 0)), 0) AS UNSIGNED) FROM media_assets m JOIN workspaces w ON w.id = m.workspace_id WHERE w.owner_id = ?"))
        .bind(ctx.user.id).fetch_one(&mut *tx).await)?;
    let added: u64 = batch
        .iter()
        .map(|(_, prepared)| {
            prepared.data.len() as u64
                + prepared
                    .thumbnail
                    .as_ref()
                    .map_or(0, |data| data.len() as u64)
        })
        .sum();
    if used.saturating_add(added) > MAX_ACCOUNT {
        return Err(failure(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Your account's 250 MB media storage limit has been reached. Delete unused media before uploading.",
        ));
    }
    for (original_name, prepared) in batch {
        let key = super::new_token();
        let asset = UploadedAsset {
            url: format!("/uploads/{key}/{}", prepared.filename),
            name: original_name.clone(),
            mime_type: prepared.mime,
        };
        let result = database(sqlx::query(&crate::db::sql("INSERT INTO media_assets (workspace_id, public_key, filename, original_name, mime_type, byte_size, width, height, alt_text, data, thumbnail, created_at, updated_at) SELECT id, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, UTC_TIMESTAMP(), UTC_TIMESTAMP() FROM workspaces WHERE id = ? AND owner_id = ?"))
        .bind(key).bind(&prepared.filename).bind(&original_name).bind(prepared.mime).bind(prepared.data.len() as u64)
        .bind(prepared.width).bind(prepared.height).bind(alt).bind(prepared.data).bind(prepared.thumbnail)
        .bind(ctx.workspace_id).bind(ctx.user.id).execute(&mut *tx).await)?;
        if result.rows_affected() == 0 {
            return Err(failure(StatusCode::NOT_FOUND, "Workspace not found."));
        }
        preview::store(&mut tx, result.last_insert_id(), prepared.previews).await?;
        uploaded.push(asset);
    }
    database(tx.commit().await)?;
    Ok(upload_response(&headers, uploaded))
}

// Store an image fetched server-side (for example a Google Maps photo chosen in
// Business Importer) in the workspace media library. The extension always comes
// from the sniffed image format, never from the requested name.
pub(super) struct FetchedImage<'a> {
    pub name: &'a str,
    pub alt: &'a str,
    pub data: Vec<u8>,
    pub compress: bool,
    /// htmx requests get compact error fragments instead of a full page.
    pub htmx: bool,
}

pub(super) async fn store_fetched_image(
    pool: &MySqlPool,
    user_id: u64,
    workspace_id: u64,
    image: FetchedImage<'_>,
) -> Result<(u64, String), Response> {
    let FetchedImage {
        name,
        alt,
        data,
        compress,
        htmx,
    } = image;
    let fail = |status: StatusCode, message: &str| {
        if htmx {
            web::error_fragment(status, message)
        } else {
            failure(status, message)
        }
    };
    if name.is_empty() || name.chars().count() > 150 || name.chars().any(char::is_control) {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "Choose a file name of 1-150 characters, without control characters.",
        ));
    }
    if !valid_alt(alt) {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            "Alt text must be 500 characters or fewer, without control characters.",
        ));
    }
    let extension = match image::guess_format(&data) {
        Ok(ImageFormat::Png) => "png",
        Ok(ImageFormat::Jpeg) => "jpg",
        Ok(ImageFormat::WebP) => "webp",
        Ok(ImageFormat::Gif) => "gif",
        _ => {
            return Err(fail(
                StatusCode::BAD_REQUEST,
                "The fetched file is not a PNG, JPEG, WebP or GIF image.",
            ));
        }
    };
    let stem = clean_stem(name.rsplit_once('.').map_or(name, |(stem, _)| stem));
    let stem: String = stem.chars().take(179 - extension.len()).collect();
    let prepared = process_upload(
        format!("{stem}.{extension}"),
        data,
        if compress {
            Processing::Compress
        } else {
            Processing::Original
        },
        htmx,
    )
    .await?;
    let mut tx = database(pool.begin().await)?;
    database(
        sqlx::query(&crate::db::sql(
            "SELECT id FROM users WHERE id = ? FOR UPDATE",
        ))
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await,
    )?;
    let used: u64 = database(sqlx::query_scalar(&crate::db::sql("SELECT CAST(COALESCE(SUM(m.byte_size + COALESCE(OCTET_LENGTH(m.thumbnail), 0)), 0) AS UNSIGNED) FROM media_assets m JOIN workspaces w ON w.id = m.workspace_id WHERE w.owner_id = ?"))
        .bind(user_id).fetch_one(&mut *tx).await)?;
    let added = prepared.data.len() as u64
        + prepared
            .thumbnail
            .as_ref()
            .map_or(0, |data| data.len() as u64);
    if used.saturating_add(added) > MAX_ACCOUNT {
        return Err(fail(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Your account's 250 MB media storage limit has been reached. Delete unused media before uploading.",
        ));
    }
    let key = super::new_token();
    let url = format!("/uploads/{key}/{}", prepared.filename);
    let result = database(sqlx::query(&crate::db::sql("INSERT INTO media_assets (workspace_id, public_key, filename, original_name, mime_type, byte_size, width, height, alt_text, data, thumbnail, created_at, updated_at) SELECT id, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, UTC_TIMESTAMP(), UTC_TIMESTAMP() FROM workspaces WHERE id = ? AND owner_id = ?"))
    .bind(key).bind(&prepared.filename).bind(&prepared.filename).bind(prepared.mime).bind(prepared.data.len() as u64)
    .bind(prepared.width).bind(prepared.height).bind(alt).bind(prepared.data).bind(prepared.thumbnail)
    .bind(workspace_id).bind(user_id).execute(&mut *tx).await)?;
    if result.rows_affected() == 0 {
        return Err(fail(StatusCode::NOT_FOUND, "Workspace not found."));
    }
    let id = result.last_insert_id();
    database(tx.commit().await)?;
    Ok((id, url))
}

struct Asset {
    id: u64,
    key: String,
    filename: String,
    name: String,
    mime: String,
    size: u64,
    width: Option<u32>,
    height: Option<u32>,
    alt: String,
}

impl Asset {
    fn from_row(row: MySqlRow) -> Self {
        Self {
            id: row.get("id"),
            key: row.get("public_key"),
            filename: row.get("filename"),
            name: row.get("original_name"),
            mime: row.get("mime_type"),
            size: row.get("byte_size"),
            width: row.get("width"),
            height: row.get("height"),
            alt: row.get("alt_text"),
        }
    }

    fn url(&self) -> String {
        format!("/uploads/{}/{}", self.key, self.filename)
    }
    fn image(&self) -> bool {
        self.mime.starts_with("image/")
    }
}

fn asset_payload(asset: &Asset) -> serde_json::Value {
    serde_json::json!({
        "id": asset.id,
        "url": asset.url(),
        "name": asset.name,
        "mime_type": asset.mime,
        "size": size_label(asset.size),
        "thumbnail_url": asset.image().then(|| format!("/uploads/{}/thumbnail", asset.key)),
        "alt_text": asset.alt,
    })
}

async fn load(state: &AppState, ctx: &Context, id: u64) -> Result<Asset, Response> {
    database(
        sqlx::query(&crate::db::sql(&format!(
            "{METADATA} WHERE m.id = ? AND m.workspace_id = ? AND w.owner_id = ?"
        )))
        .bind(id)
        .bind(ctx.workspace_id)
        .bind(ctx.user.id)
        .fetch_optional(&state.pool)
        .await,
    )?
    .map(Asset::from_row)
    .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Media not found."))
}

async fn lock_asset(
    tx: &mut Transaction<'_, MySql>,
    ctx: &Context,
    id: u64,
) -> Result<Asset, Response> {
    database(
        sqlx::query(&crate::db::sql(
            "SELECT id FROM users WHERE id = ? FOR UPDATE",
        ))
        .bind(ctx.user.id)
        .fetch_one(&mut **tx)
        .await,
    )?;
    database(
        sqlx::query(&crate::db::sql(&format!(
            "{METADATA} WHERE m.id = ? AND m.workspace_id = ? AND w.owner_id = ? FOR UPDATE"
        )))
        .bind(id)
        .bind(ctx.workspace_id)
        .bind(ctx.user.id)
        .fetch_optional(&mut **tx)
        .await,
    )?
    .map(Asset::from_row)
    .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Media not found."))
}

async fn remember_filename(tx: &mut Transaction<'_, MySql>, asset: &Asset) -> Result<(), Response> {
    database(sqlx::query(&crate::db::sql("INSERT INTO media_filenames (media_id, filename) VALUES (?, ?) ON DUPLICATE KEY UPDATE media_id = media_id"))
        .bind(asset.id).bind(&asset.filename).execute(&mut **tx).await)?;
    Ok(())
}

fn size_label(size: u64) -> String {
    if size >= 1024 * 1024 {
        format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
    } else if size >= 1024 {
        format!("{:.0} KB", size as f64 / 1024.0)
    } else {
        format!("{size} bytes")
    }
}

fn file_icon() -> &'static str {
    r#"<svg class="size-12 text-brand/70" viewBox="0 0 24 24" aria-hidden="true"><path d="M14 3H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V9Z"/><path d="M14 3v6h6M8 13h8M8 17h5"/></svg>"#
}

fn upload_form(ctx: &Context) -> String {
    let hidden = hidden(ctx);
    format!(
        r#"<dialog id="media-upload-dialog" data-media-dialog class="fixed inset-0 m-auto max-h-[90dvh] w-[calc(100%-2rem)] max-w-2xl overflow-y-auto rounded-xl border border-slate-200 bg-white p-5 text-[var(--ink)] shadow-xl backdrop:bg-slate-950/50 sm:p-7" aria-labelledby="upload-heading"><div class="mb-5 flex items-center justify-between gap-4"><h2 class="m-0 text-xl" id="upload-heading">Upload media</h2><form method="dialog"><button class="grid size-9 place-items-center rounded-md p-0 text-slate-500 hover:bg-slate-100" aria-label="Close upload" type="submit"><svg class="size-5" viewBox="0 0 24 24" aria-hidden="true"><path d="m6 6 12 12M18 6 6 18"/></svg></button></form></div>
<form method="post" action="/ord-manage/media/upload" enctype="multipart/form-data" data-media-upload>{hidden}
<label class="mt-0 flex cursor-pointer flex-col items-center gap-3 rounded-xl border-2 border-dashed border-slate-200 bg-slate-50 px-5 py-8 text-center transition-colors hover:border-brand/50 focus-within:ring-2 focus-within:ring-brand data-[dragging=true]:border-brand data-[dragging=true]:bg-brand/10" data-media-dropzone>
<input class="sr-only" type="file" name="file" id="media-file" accept="{ACCEPT}" multiple required data-media-file aria-describedby="media-upload-help media-file-status">
<span class="grid size-12 place-items-center rounded-xl bg-brand/10 text-brand"><svg class="size-6" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 16V3m-5 5 5-5 5 5M4 15v5h16v-5"/></svg></span>
<span class="text-base font-semibold text-[var(--ink)]">Drop files here, or <span class="text-brand underline underline-offset-4">browse files</span></span><span class="text-sm text-slate-500">Select up to 20 images or files at once.</span></label>
<p class="mt-3 text-sm text-slate-500" id="media-upload-help">PNG, JPEG, WebP, GIF, PDF, TXT, CSV, ZIP, and Office documents. Up to 10 MB per file and 50 MB per upload; images up to 16 megapixels. 250 MB total storage per account.</p>
<p class="mt-2 text-sm font-semibold text-brand" id="media-file-status" data-media-file-status role="status" aria-live="polite"></p>
<div class="mt-4 grid grid-cols-2 gap-3 sm:grid-cols-3" data-media-preview hidden></div>
{AVIF_OPTION}
<label class="mb-2 mt-5 text-sm font-semibold" for="upload-alt">Alt text <span class="font-normal text-slate-500">(optional)</span></label><input id="upload-alt" name="alt_text" maxlength="500" placeholder="Describe the image for someone who cannot see it.">
<p class="mt-2 text-xs text-slate-500">Used for all selected images. You can edit each file's alt text after uploading.</p>
<div class="mt-5 flex flex-wrap items-center justify-between gap-4"><p class="max-w-2xl text-sm text-amber-800">Files are public to anyone with their media URL. Do not upload sensitive documents.</p><button class="inline-flex items-center gap-2 rounded-md bg-brand px-4 py-3 font-semibold text-white hover:bg-brand-dark" type="submit"><svg class="size-4" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 16V3m-5 5 5-5 5 5M4 15v5h16v-5"/></svg><span data-upload-label>Upload files</span></button></div></form></dialog>"#
    )
}

fn asset_card(asset: &Asset) -> String {
    let id = asset.id;
    let name = web::escape(&asset.name);
    let preview = if asset.image() {
        format!(
            r#"<img class="h-full w-full object-contain p-3" src="/uploads/{}/thumbnail" alt="{}" loading="lazy" decoding="async">"#,
            asset.key,
            web::escape(&asset.alt)
        )
    } else {
        file_icon().into()
    };
    let kind = if asset.image() && asset.alt.trim().is_empty() {
        "No alt text".into()
    } else {
        web::escape(&asset.mime)
    };
    let size = size_label(asset.size);
    let avif_id = if avif::supported(&asset.mime) {
        format!(r#" data-avif-id="{id}""#)
    } else {
        String::new()
    };
    format!(
        r#"<article class="relative overflow-hidden rounded-xl border border-slate-200 bg-white shadow-sm"><label class="absolute left-3 top-3 z-10 grid size-7 cursor-pointer place-items-center rounded-md border border-slate-300 bg-white/95 has-checked:border-brand has-checked:bg-brand" title="Select {name}"><input class="peer sr-only" type="checkbox" name="media_{id}" value="1" data-media-check{avif_id} aria-label="Select {name}"><svg class="size-4 text-transparent peer-checked:text-white" viewBox="0 0 24 24" aria-hidden="true"><path d="m5 12 4 4L19 6"/></svg></label><a class="flex h-44 items-center justify-center bg-slate-50" href="/ord-manage/media/{id}" aria-label="Edit media: {name}">{preview}</a><div class="p-4"><a class="block truncate font-semibold text-[var(--ink)] hover:text-brand" href="/ord-manage/media/{id}" title="{name}">{name}</a><p class="mt-1 truncate text-xs text-slate-500">{size} · {kind}</p><div class="mt-4 flex items-center justify-between gap-3 text-sm"><a class="font-semibold" href="/ord-manage/media/{id}">Details &amp; URL</a><a class="text-red-700 hover:text-red-800" href="/ord-manage/media/{id}/delete">Delete</a></div></div></article>"#
    )
}

async fn picker(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    if value(&query, "workspace_id").parse::<u64>().ok() != Some(ctx.workspace_id) {
        return Err(failure(
            StatusCode::CONFLICT,
            "Your active workspace changed. Reopen the entry in the correct workspace.",
        ));
    }
    let search = value(&query, "q").trim();
    if search.chars().count() > 100 || search.chars().any(char::is_control) {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Use a shorter file name to search.",
        ));
    }
    let current = value(&query, "page")
        .parse::<u64>()
        .ok()
        .filter(|page| (1..=10000).contains(page))
        .unwrap_or(1);
    let mut assets = database(
        sqlx::query(&crate::db::sql(&format!("{METADATA} WHERE m.workspace_id = ? AND w.owner_id = ? AND LOCATE(?, m.original_name) > 0 ORDER BY m.created_at DESC, m.id DESC LIMIT ? OFFSET ?")))
            .bind(ctx.workspace_id)
            .bind(ctx.user.id)
            .bind(search)
            .bind(PAGE_SIZE + 1)
            .bind((current - 1) * PAGE_SIZE)
            .fetch_all(&state.pool)
            .await,
    )?;
    let more = assets.len() > PAGE_SIZE as usize;
    assets.truncate(PAGE_SIZE as usize);
    let assets: Vec<_> = assets
        .into_iter()
        .map(Asset::from_row)
        .map(|asset| asset_payload(&asset))
        .collect();
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({ "assets": assets, "page": current, "has_more": more })),
    )
        .into_response())
}

async fn library(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let unused = value(&query, "filter") == "unused";
    let total: i64 = database(sqlx::query_scalar(&crate::db::sql("SELECT COUNT(*) FROM media_assets m JOIN workspaces w ON w.id = m.workspace_id WHERE m.workspace_id = ? AND w.owner_id = ?"))
        .bind(ctx.workspace_id).bind(ctx.user.id).fetch_one(&state.pool).await)?;
    let unused_total: i64 = database(sqlx::query_scalar(&crate::db::sql(&format!("SELECT COUNT(*) FROM media_assets m JOIN workspaces w ON w.id = m.workspace_id WHERE m.workspace_id = ? AND w.owner_id = ? AND {UNUSED}")))
        .bind(ctx.workspace_id).bind(ctx.user.id).fetch_one(&state.pool).await)?;
    let missing = value(&query, "filter") == "missing-alt";
    let missing_total: i64 = database(sqlx::query_scalar(&crate::db::sql(&format!("SELECT COUNT(*) FROM media_assets m JOIN workspaces w ON w.id = m.workspace_id WHERE m.workspace_id = ? AND w.owner_id = ? AND {}", alt::MISSING)))
        .bind(ctx.workspace_id).bind(ctx.user.id).fetch_one(&state.pool).await)?;
    let shown = if missing {
        missing_total
    } else if unused {
        unused_total
    } else {
        total
    };
    let pages = (shown as u64).div_ceil(PAGE_SIZE).max(1);
    let current = value(&query, "page")
        .parse::<u64>()
        .unwrap_or(1)
        .clamp(1, pages);
    let only = if missing {
        format!(" AND {}", alt::MISSING)
    } else if unused {
        format!(" AND {UNUSED}")
    } else {
        String::new()
    };
    let rows = database(sqlx::query(&crate::db::sql(&format!("{METADATA} WHERE m.workspace_id = ? AND w.owner_id = ?{only} ORDER BY m.created_at DESC, m.id DESC LIMIT ? OFFSET ?")))
        .bind(ctx.workspace_id).bind(ctx.user.id).bind(PAGE_SIZE).bind((current - 1) * PAGE_SIZE).fetch_all(&state.pool).await)?;
    let cards = rows
        .into_iter()
        .map(Asset::from_row)
        .map(|asset| asset_card(&asset))
        .collect::<String>();
    let cards = if cards.is_empty() && missing {
        r#"<section class="col-span-full rounded-xl border border-slate-200 bg-white px-6 py-12 text-center"><h2>No images are missing alt text.</h2></section>"#.to_owned()
    } else if cards.is_empty() && unused {
        r#"<section class="col-span-full flex flex-col items-center rounded-xl border border-slate-200 bg-white px-6 py-12 text-center"><h2 class="mb-2 mt-5 text-2xl">Everything is in use.</h2><p class="text-slate-500">No unreferenced files found in this workspace.</p></section>"#.to_owned()
    } else if cards.is_empty() {
        format!(
            r#"<section class="col-span-full flex flex-col items-center rounded-xl border border-slate-200 bg-white px-6 py-12 text-center">{}<h2 class="mb-2 mt-5 text-2xl">A home for your images and files.</h2><p class="text-slate-500">Choose Upload media to add your first image or file.</p></section>"#,
            file_icon()
        )
    } else {
        cards
    };
    let filter = if missing {
        "filter=missing-alt&"
    } else if unused {
        "filter=unused&"
    } else {
        ""
    };
    let mut pagination = String::new();
    if current > 1 {
        pagination.push_str(&format!(
            r#"<a href="/ord-manage/media?{filter}page={}">Previous</a>"#,
            current - 1
        ));
    }
    if current < pages {
        pagination.push_str(&format!(
            r#"<a class="ml-auto" href="/ord-manage/media?{filter}page={}">Next</a>"#,
            current + 1
        ));
    }
    let notice = match value(&query, "uploaded")
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=MAX_FILES).contains(n))
    {
        Some(1) => "File uploaded.".to_owned(),
        Some(count) => format!("{count} files uploaded."),
        None if value(&query, "deleted")
            .parse::<usize>()
            .is_ok_and(|n| n > 0) =>
        {
            match value(&query, "deleted").parse::<usize>().unwrap() {
                1 => "1 media file deleted.".to_owned(),
                n => format!("{n} media files deleted."),
            }
        }
        None => String::new(),
    };
    let notice = match value(&query, "saved_alt").parse::<u64>() {
        Ok(0) if missing => "No changes saved.".to_owned(),
        Ok(1) if missing => "Alt text saved for 1 image.".to_owned(),
        Ok(n) if missing && n <= PAGE_SIZE => format!("Alt text saved for {n} images."),
        _ => notice,
    };
    let mut warning = false;
    let notice = match (
        value(&query, "converted").parse::<u64>(),
        value(&query, "skipped").parse::<u64>(),
        value(&query, "failed").parse::<u64>(),
    ) {
        (Ok(done), Ok(skipped), Ok(failed))
            if done <= PAGE_SIZE && skipped <= PAGE_SIZE && failed <= PAGE_SIZE =>
        {
            warning = failed > 0;
            let mut message = format!("Converted to AVIF: {done}.");
            if skipped > 0 {
                message.push_str(&format!(
                    " Skipped animations or unsupported files: {skipped}."
                ));
            }
            if warning {
                message.push_str(&format!(" Could not confirm conversion for {failed} file(s). Check the selection before retrying."));
            }
            message
        }
        _ => notice,
    };
    let message = if notice.is_empty() {
        String::new()
    } else if warning {
        format!(
            r#"<p class="mb-5 rounded-md bg-slate-50 p-4 text-amber-800" role="alert">{notice}</p>"#
        )
    } else {
        format!(
            r#"<p class="mb-5 rounded-md bg-emerald-50 p-4 text-emerald-800" role="status">{notice}</p>"#
        )
    };
    let upload = upload_form(&ctx);
    let upload = if value(&query, "upload") == "1" {
        upload.replacen("<dialog ", "<dialog open ", 1)
    } else {
        upload
    };
    let hidden = hidden(&ctx);
    let all_current = if unused || missing {
        ""
    } else {
        r#" aria-current="page""#
    };
    let unused_current = if unused {
        r#" aria-current="page""#
    } else {
        ""
    };
    let missing_current = if missing {
        r#" aria-current="page""#
    } else {
        ""
    };
    let heading = if missing {
        "Images without alt text"
    } else if unused {
        "Unused media"
    } else {
        "Your media"
    };
    let filter_note = if missing && shown > 0 {
        r#"<p class="mb-5 text-sm text-slate-500">Select images to review alt text in your site language. Ord AI sends selected thumbnails to OpenAI. API charges may apply. Skip decorative images. <a href="/ord-manage/plugins/ord-ai/settings">Ord AI settings</a></p>"#
    } else if unused {
        r#"<p class="mb-5 text-sm text-slate-500">These files are not referenced by any entry, site field, menu, plugin setting or business import. References inside theme files cannot be detected — check the list before deleting.</p>"#
    } else {
        ""
    };
    let (endpoint, action) = if missing {
        (
            "/ord-manage/media/alt/preview",
            r#"<button type="submit" class="ml-auto rounded-md bg-brand px-4 py-3 font-semibold text-white hover:bg-brand-dark disabled:cursor-not-allowed disabled:opacity-50" data-media-alt>Generate with Ord AI</button>"#,
        )
    } else {
        (
            "/ord-manage/media/delete",
            r#"<button type="button" class="ml-auto rounded-md border border-slate-200 bg-white px-3 py-2 text-sm font-semibold text-brand disabled:cursor-not-allowed disabled:opacity-50" data-media-avif disabled>Convert to AVIF</button><button class="inline-flex items-center gap-2 rounded-md border border-red-200 bg-white px-3 py-2 text-sm font-semibold text-red-700 hover:bg-red-50 disabled:cursor-not-allowed disabled:opacity-50" type="submit" data-media-bulk-delete disabled><svg class="size-4" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 6h18M9 6V3h6v3M5 6l1 15h12l1-15M10 10v7M14 10v7"/></svg>Delete selected</button>"#,
        )
    };
    let body = format!(
        r#"<section class="w-full"><header class="mb-6 flex flex-wrap items-start justify-between gap-4"><div><h1>Media library</h1><p class="text-slate-500">Your workspace's images, documents, and useful little extras.</p></div><a class="inline-flex shrink-0 items-center gap-2 rounded-md bg-brand px-4 py-3 font-semibold text-white hover:bg-brand-dark hover:text-white" href="/ord-manage/media?upload=1" data-open-media-upload aria-controls="media-upload-dialog" aria-haspopup="dialog"><svg class="size-5" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>Upload media</a></header>{message}{upload}<nav class="forms-nav" aria-label="Media filters"><a href="/ord-manage/media"{all_current}>All files ({total})</a><a href="/ord-manage/media?filter=unused"{unused_current}>Unused files ({unused_total})</a><a href="/ord-manage/media?filter=missing-alt"{missing_current}>Missing alt text ({missing_total})</a></nav>{filter_note}<div class="mb-4 flex items-center justify-between gap-4"><h2 class="m-0 text-xl">{heading}</h2><span class="text-sm text-slate-500">{shown} files · Page {current} of {pages}</span></div><form method="post" action="{endpoint}">{hidden}<div class="mb-4 flex flex-wrap items-center gap-3 rounded-lg border border-slate-200 bg-slate-50 px-4 py-3" data-media-bulk><label class="flex cursor-pointer items-center gap-2 text-sm font-semibold"><input class="size-4 accent-brand" type="checkbox" data-media-select-all>Select all</label><span class="text-sm text-slate-500" data-media-bulk-count role="status"></span>{action}</div><div class="grid grid-cols-1 gap-5 min-[500px]:grid-cols-2 xl:grid-cols-3 2xl:grid-cols-4">{cards}</div></form><nav class="mt-6 flex gap-4" aria-label="Media pages">{pagination}</nav><script src="/assets/media.js?v=avif1" defer></script></section>"#
    );
    Ok(page(&state, &ctx, "Media", &body).await)
}

fn replacement_form(asset: &Asset, ctx: &Context) -> String {
    let id = asset.id;
    let name = web::escape(&asset.name);
    let hidden = hidden(ctx);
    format!(
        r#"<dialog id="media-replace-dialog" data-media-dialog class="fixed inset-0 m-auto max-h-[90dvh] w-[calc(100%-2rem)] max-w-2xl overflow-y-auto rounded-xl border border-slate-200 bg-white p-5 text-[var(--ink)] shadow-xl backdrop:bg-slate-950/50 sm:p-7" aria-labelledby="replace-heading">
<div class="mb-5 flex items-center justify-between gap-4"><h2 class="m-0 text-xl" id="replace-heading">Replace image</h2><form method="dialog"><button class="grid size-9 place-items-center rounded-md p-0 text-slate-500 hover:bg-slate-100" aria-label="Close replacement" type="submit"><svg class="size-5" viewBox="0 0 24 24" aria-hidden="true"><path d="m6 6 12 12M18 6 6 18"/></svg></button></form></div>
<p class="mb-5 text-sm text-slate-600 [overflow-wrap:anywhere]">Replace <strong>{name}</strong> everywhere it is used. Its name and alt text are preserved. Changing image format updates the extension; previous URLs keep working.</p>
<form method="post" action="/ord-manage/media/{id}/replace" enctype="multipart/form-data" data-media-upload data-media-replace data-max-files="1" data-max-bytes="{MAX_FILE}">{hidden}
<label class="mt-0 flex cursor-pointer flex-col items-center gap-3 rounded-xl border-2 border-dashed border-slate-200 bg-slate-50 px-5 py-8 text-center transition-colors hover:border-brand/50 focus-within:ring-2 focus-within:ring-brand data-[dragging=true]:border-brand data-[dragging=true]:bg-brand/10" data-media-dropzone>
<input class="sr-only" type="file" name="file" id="replacement-file" accept=".png,.jpg,.jpeg,.webp,.gif" required data-media-file aria-describedby="replacement-help replacement-status">
<svg class="size-8 text-brand" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 16V3m-5 5 5-5 5 5M4 15v5h16v-5"/></svg><span class="font-semibold text-brand">Choose a new image or drop it here</span></label>
<p class="mt-3 text-sm text-slate-500" id="replacement-help">PNG, JPEG, WebP, or GIF. Up to 10 MB and 16 megapixels. The current image is only replaced after a successful upload.</p>
<p class="mt-2 text-sm font-semibold text-brand" id="replacement-status" data-media-file-status role="status" aria-live="polite"></p>
<div class="mt-4 grid grid-cols-2 gap-3 sm:grid-cols-3" data-media-preview hidden></div>
{AVIF_OPTION}
<button class="mt-5 rounded-md bg-brand px-4 py-3 font-semibold text-white hover:bg-brand-dark" type="submit"><span data-upload-label>Replace image</span></button></form></dialog>"#
    )
}

fn detail_body(asset: &Asset, ctx: &Context, notice: &str) -> String {
    let id = asset.id;
    let name = web::escape(&asset.name);
    let alt = web::escape(&asset.alt);
    let url = web::escape(&asset.url());
    let size = size_label(asset.size);
    let mime = web::escape(&asset.mime);
    let dimensions = asset
        .width
        .zip(asset.height)
        .map(|(w, h)| format!(" · {w} × {h} px"))
        .unwrap_or_default();
    let preview = if asset.image() {
        format!(
            r#"<img class="max-h-[520px] w-full object-contain" src="/uploads/{}/preview/1152" alt="{alt}" decoding="async">"#,
            asset.key
        )
    } else {
        format!(
            r#"<div class="grid min-h-64 place-items-center gap-4 p-10">{}<a href="{url}">Download file</a></div>"#,
            file_icon()
        )
    };
    let hidden = hidden(ctx);
    let (replace_button, replace_dialog) = if asset.image() {
        (
            format!(
                r#"<a class="mt-5 inline-flex items-center gap-2 rounded-md border border-brand/25 px-4 py-3 text-sm font-semibold text-brand hover:bg-brand/5" href="/ord-manage/media/{id}?replace=1" data-open-media-upload aria-controls="media-replace-dialog" aria-haspopup="dialog"><svg class="size-4" viewBox="0 0 24 24" aria-hidden="true"><path d="M20 7h-9m5-4 4 4-4 4M4 17h9m-5 4-4-4 4-4"/></svg>Replace image</a>"#
            ),
            replacement_form(asset, ctx),
        )
    } else {
        (String::new(), String::new())
    };
    format!(
        r#"<section class="w-full"><nav class="mb-5 text-sm" aria-label="Breadcrumb"><a href="/ord-manage/media">Media</a><span class="px-2 text-slate-400">/</span><span class="text-slate-500">File details</span></nav>{notice}<h1 class="mb-6 [overflow-wrap:anywhere]">{name}</h1>
<div class="grid items-start gap-6 xl:grid-cols-[minmax(0,1fr)_340px]"><div class="min-w-0 overflow-hidden rounded-xl border border-slate-200 bg-white p-5">{preview}{replace_button}</div>
<aside class="min-w-0 rounded-xl border border-slate-200 bg-white p-5"><p class="text-sm text-slate-500 [overflow-wrap:anywhere]">{mime} · {size}{dimensions}</p>
<label for="media-url-{id}">Media URL</label><input class="text-sm!" id="media-url-{id}" readonly value="{url}" data-media-url="{url}"><button class="mt-3 inline-flex items-center gap-2 rounded-md border border-slate-200 px-3 py-2 text-sm font-semibold text-brand hover:bg-brand/5" type="button" data-copy-media-url aria-controls="media-url-{id}"><svg class="size-4" viewBox="0 0 24 24" aria-hidden="true"><rect x="8" y="8" width="12" height="13" rx="2"/><path d="M16 8V3H3v13h5"/></svg>Copy URL</button><p class="mt-2 text-sm text-brand" data-copy-status role="status"></p><a class="mt-3 block text-sm" href="{url}" target="_blank" rel="noopener noreferrer">Open original file</a>
<form method="post" action="/ord-manage/media/{id}" class="mt-5 border-t border-slate-200 pt-1">{hidden}<label for="media-filename">File name</label><input id="media-filename" name="filename" value="{name}" maxlength="180" required aria-describedby="filename-help"><p class="mt-2 text-xs leading-relaxed text-slate-500" id="filename-help">Keep the file type unchanged. Spaces are replaced in the URL, and previous URLs keep working.</p>
<label for="media-alt">Alt text</label><input id="media-alt" name="alt_text" value="{alt}" maxlength="500" aria-describedby="alt-help"><p class="mt-2 text-xs leading-relaxed text-slate-500" id="alt-help">For images, describe what's shown for screen readers. Leave blank for a purely decorative image.</p><button class="mt-4 rounded-md bg-brand px-4 py-3 font-semibold text-white hover:bg-brand-dark" type="submit">Save</button></form>
<a class="mt-6 block border-t border-slate-200 pt-4 text-sm font-semibold text-red-700 hover:text-red-800" href="/ord-manage/media/{id}/delete">Delete media</a></aside></div>{replace_dialog}<script src="/assets/media.js?v=avif1" defer></script></section>"#
    )
}

async fn detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(query): Query<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let asset = load(&state, &ctx, id).await?;
    let notice = if value(&query, "uploaded") == "1" {
        "File uploaded."
    } else if value(&query, "saved") == "1" {
        "Media details saved."
    } else if value(&query, "replaced") == "1" {
        "Image replaced."
    } else {
        ""
    };
    let notice = if notice.is_empty() {
        String::new()
    } else {
        format!(
            r#"<p class="mb-5 rounded-md bg-emerald-50 p-4 text-emerald-800" role="status">{notice}</p>"#
        )
    };
    let body = detail_body(&asset, &ctx, &notice);
    let body = if value(&query, "replace") == "1" && asset.image() {
        body.replacen(
            "<dialog id=\"media-replace-dialog\"",
            "<dialog open id=\"media-replace-dialog\"",
            1,
        )
    } else {
        body
    };
    Ok(page(&state, &ctx, "Media details", &body).await)
}

async fn update_details(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let mut tx = database(state.pool.begin().await)?;
    let asset = lock_asset(&mut tx, &ctx, id).await?;
    if values
        .keys()
        .any(|key| !["csrf", "workspace_id", "alt_text", "filename"].contains(&key.as_str()))
        || !valid_alt(value(&values, "alt_text").trim())
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Alt text must be 500 characters or fewer, without control characters.",
        ));
    }
    let name = values
        .get("filename")
        .map_or(asset.name.as_str(), |name| name.trim());
    let filename =
        normalized_filename(name).map_err(|message| failure(StatusCode::BAD_REQUEST, message))?;
    if !filename_matches_mime(&filename, &asset.mime) {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Keep the file's current type when renaming it. Use Replace image to upload a different image format.",
        ));
    }
    if filename != asset.filename {
        remember_filename(&mut tx, &asset).await?;
    }
    let alt = values
        .get("alt_text")
        .map_or(asset.alt.as_str(), |alt| alt.trim());
    database(sqlx::query(&crate::db::sql("UPDATE media_assets SET filename = ?, original_name = ?, alt_text = ?, updated_at = UTC_TIMESTAMP() WHERE id = ? AND workspace_id = ?"))
        .bind(filename).bind(name).bind(alt).bind(id).bind(ctx.workspace_id).execute(&mut *tx).await)?;
    database(tx.commit().await)?;
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/media/{id}?saved=1"),
    ))
}

async fn replace_image(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    multipart: Multipart,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let initial = load(&state, &ctx, id).await?;
    if !initial.image() {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Only images can be replaced here.",
        ));
    }
    let (values, files) = read_upload_form(multipart, 1, MAX_FILE).await?;
    verify(&state, &headers, &ctx, &values)?;
    if values
        .keys()
        .any(|key| !["csrf", "workspace_id", "avif"].contains(&key.as_str()))
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Replacement does not change alt text. Save it separately in File details.",
        ));
    }
    let (name, bytes) = files.into_iter().next().ok_or_else(|| {
        failure(
            StatusCode::BAD_REQUEST,
            "Choose an image to replace this file.",
        )
    })?;
    let prepared = process_upload(
        name,
        bytes,
        Processing::from_form(&values),
        web::is_htmx(&headers),
    )
    .await?;
    if !prepared.mime.starts_with("image/") {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Choose a PNG, JPEG, WebP, or GIF image.",
        ));
    }
    let updated = save_replacement(&state, &ctx, id, prepared, None).await?;
    if accepts_json(&headers) {
        return Ok((
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Json(serde_json::json!({ "asset": asset_payload(&updated) })),
        )
            .into_response());
    }
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/media/{id}?replaced=1"),
    ))
}

async fn save_replacement(
    state: &AppState,
    ctx: &Context,
    id: u64,
    prepared: Prepared,
    source_digest: Option<String>,
) -> Result<Asset, Response> {
    let mut tx = database(state.pool.begin().await)?;
    let asset = lock_asset(&mut tx, ctx, id).await?;
    if let Some(digest) = source_digest {
        // Encoding happens outside the transaction. Don't overwrite a newer replacement.
        let current: bool = database(
            sqlx::query_scalar(&crate::db::sql(
                "SELECT SHA2(data, 256) = ? FROM media_assets WHERE id = ? FOR UPDATE",
            ))
            .bind(digest)
            .bind(id)
            .fetch_one(&mut *tx)
            .await,
        )?;
        if !current {
            return Err(failure(
                StatusCode::CONFLICT,
                "The image changed. Refresh and try again.",
            ));
        }
    }
    let used: u64 = database(sqlx::query_scalar(&crate::db::sql("SELECT CAST(COALESCE(SUM(m.byte_size + COALESCE(OCTET_LENGTH(m.thumbnail), 0)), 0) AS UNSIGNED) FROM media_assets m JOIN workspaces w ON w.id = m.workspace_id WHERE w.owner_id = ? AND m.id <> ?"))
        .bind(ctx.user.id).bind(id).fetch_one(&mut *tx).await)?;
    let added = prepared.data.len() as u64
        + prepared
            .thumbnail
            .as_ref()
            .map_or(0, |data| data.len() as u64);
    if used.saturating_add(added) > MAX_ACCOUNT {
        return Err(failure(
            StatusCode::PAYLOAD_TOO_LARGE,
            "This replacement would exceed your account's 250 MB media storage limit.",
        ));
    }
    let (filename, original_name) = if asset.mime == prepared.mime {
        (asset.filename.clone(), asset.name.clone())
    } else {
        let extension = prepared
            .filename
            .rsplit_once('.')
            .map(|(_, extension)| extension)
            .unwrap_or_default();
        let name = with_extension(&asset.name, extension);
        let filename = normalized_filename(&name)
            .map_err(|message| failure(StatusCode::BAD_REQUEST, message))?;
        (filename, name)
    };
    if filename != asset.filename {
        remember_filename(&mut tx, &asset).await?;
    }
    let byte_size = prepared.data.len() as u64;
    let updated = Asset {
        id,
        key: asset.key.clone(),
        filename: filename.clone(),
        name: original_name.clone(),
        mime: prepared.mime.to_owned(),
        size: byte_size,
        width: prepared.width,
        height: prepared.height,
        alt: asset.alt.clone(),
    };
    database(sqlx::query(&crate::db::sql("UPDATE media_assets SET filename = ?, original_name = ?, mime_type = ?, byte_size = ?, width = ?, height = ?, data = ?, thumbnail = ?, updated_at = UTC_TIMESTAMP() WHERE id = ? AND workspace_id = ?"))
        .bind(filename).bind(original_name).bind(prepared.mime).bind(byte_size)
        .bind(prepared.width).bind(prepared.height).bind(prepared.data).bind(prepared.thumbnail)
        .bind(id).bind(ctx.workspace_id).execute(&mut *tx).await)?;
    database(
        sqlx::query(&crate::db::sql(
            "DELETE FROM media_previews WHERE media_id = ?",
        ))
        .bind(id)
        .execute(&mut *tx)
        .await,
    )?;
    preview::store(&mut tx, id, prepared.previews).await?;
    database(tx.commit().await)?;
    Ok(updated)
}

async fn confirm_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    let asset = load(&state, &ctx, id).await?;
    let name = web::escape(&asset.name);
    let hidden = hidden(&ctx);
    let body = format!(
        r#"<section class="w-full rounded-xl border border-slate-200 bg-white p-7"><h1>Delete media?</h1><p class="my-5 text-slate-600 [overflow-wrap:anywhere]">Permanently delete <strong>{name}</strong>? Its media URL will stop working, including links already used in your content. This cannot be undone.</p><form method="post" action="/ord-manage/media/{id}/delete">{hidden}<input type="hidden" name="confirm" value="delete"><div class="flex flex-wrap items-center gap-5"><button class="rounded-md bg-red-700 px-4 py-3 font-semibold text-white hover:bg-red-800" type="submit">Delete permanently</button><a href="/ord-manage/media/{id}">Cancel</a></div></form></section>"#
    );
    Ok(page(&state, &ctx, "Delete media", &body).await)
}

async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    load(&state, &ctx, id).await?;
    if value(&values, "confirm") != "delete"
        || values
            .keys()
            .any(|key| !["csrf", "workspace_id", "confirm"].contains(&key.as_str()))
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Confirm deletion before deleting this media.",
        ));
    }
    let result = database(
        sqlx::query(&crate::db::sql(
            "DELETE FROM media_assets WHERE id = ? AND workspace_id = ?",
        ))
        .bind(id)
        .bind(ctx.workspace_id)
        .execute(&state.pool)
        .await,
    )?;
    if result.rows_affected() == 0 {
        return Err(failure(StatusCode::NOT_FOUND, "Media not found."));
    }
    Ok(web::redirect(&headers, "/ord-manage/media?deleted=1"))
}

async fn bulk_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let mut ids: Vec<u64> = values
        .keys()
        .filter_map(|key| key.strip_prefix("media_")?.parse::<u64>().ok())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids.truncate(200);
    if ids.is_empty()
        || values.keys().any(|key| {
            !["csrf", "workspace_id", "confirm"].contains(&key.as_str())
                && !key.starts_with("media_")
        })
    {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Select media files to delete.",
        ));
    }
    if value(&values, "confirm") != "delete" {
        let count = ids.len();
        let files = if count == 1 { "file" } else { "files" };
        let boxes = ids
            .iter()
            .map(|id| format!(r#"<input type="hidden" name="media_{id}" value="1">"#))
            .collect::<String>();
        let hidden = hidden(&ctx);
        let body = format!(
            r#"<section class="w-full rounded-xl border border-slate-200 bg-white p-7"><h1>Delete {count} media {files}?</h1><p class="my-5 text-slate-600">Permanently delete the selected {files}? Their media URLs will stop working, including links already used in your content. This cannot be undone.</p><form method="post" action="/ord-manage/media/delete">{hidden}{boxes}<input type="hidden" name="confirm" value="delete"><div class="flex flex-wrap items-center gap-5"><button class="rounded-md bg-red-700 px-4 py-3 font-semibold text-white hover:bg-red-800" type="submit">Delete permanently</button><a href="/ord-manage/media">Cancel</a></div></form></section>"#
        );
        return Ok(page(&state, &ctx, "Delete media", &body).await);
    }
    let placeholders = std::iter::repeat_n("?", ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = crate::db::sql(&format!(
        "DELETE FROM media_assets WHERE workspace_id = ? AND id IN ({placeholders})"
    ));
    let mut query = sqlx::query(&sql).bind(ctx.workspace_id);
    for id in &ids {
        query = query.bind(id);
    }
    let result = database(query.execute(&state.pool).await)?;
    Ok(web::redirect(
        &headers,
        &format!("/ord-manage/media?deleted={}", result.rows_affected()),
    ))
}

pub(super) fn valid_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

async fn download(
    State(state): State<AppState>,
    Path((key, filename)): Path<(String, String)>,
) -> PageResult {
    if !valid_key(&key) {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    let row = database(sqlx::query(&crate::db::sql("SELECT m.filename, m.mime_type, m.data FROM media_assets m WHERE m.public_key = ? AND (CAST(m.filename AS BINARY) = ? OR EXISTS (SELECT 1 FROM media_filenames f WHERE f.media_id = m.id AND f.filename = CAST(? AS BINARY)))"))
        .bind(&key).bind(&filename).bind(&filename).fetch_optional(&state.pool).await)?
        .ok_or_else(|| StatusCode::NOT_FOUND.into_response())?;
    if row.get::<&str, _>("filename") != filename {
        let current: &str = row.get("filename");
        return Ok((
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, format!("/uploads/{key}/{current}"))],
        )
            .into_response());
    }
    let mime: String = row.get("mime_type");
    let disposition = format!(
        "{}; filename=\"{}\"",
        if mime.starts_with("image/") {
            "inline"
        } else {
            "attachment"
        },
        filename
    );
    Ok((
        [
            (header::CONTENT_TYPE, mime),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        row.get::<Vec<u8>, _>("data"),
    )
        .into_response())
}

fn thumbnail_response(bytes: Vec<u8>, headers: &HeaderMap) -> Response {
    use sha2::{Digest, Sha256};
    // Replacements keep the same URL and may occur within one second.
    let tag = format!(r#""{:x}""#, Sha256::digest(&bytes));
    let unchanged = headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|value| value == "*" || value.strip_prefix("W/").unwrap_or(value) == tag);
    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let mime = match image::guess_format(&bytes) {
            Ok(ImageFormat::Jpeg) => "image/jpeg",
            Ok(ImageFormat::WebP) => "image/webp",
            Ok(ImageFormat::Avif) => "image/avif",
            Ok(ImageFormat::Gif) => "image/gif",
            _ => "image/png",
        };
        ([(header::CONTENT_TYPE, mime)], bytes).into_response()
    };
    response
        .headers_mut()
        .insert(header::ETAG, tag.parse().expect("hex ETag"));
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-cache"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use sqlx::mysql::MySqlPoolOptions;
    use tower::ServiceExt;

    #[tokio::test]
    async fn thumbnail_revalidation_tracks_the_actual_image() {
        let mut headers = HeaderMap::new();
        let first = thumbnail_response(vec![1, 2], &headers);
        let tag = &first.headers()[header::ETAG];
        assert_eq!(first.headers()[header::CACHE_CONTROL], "private, no-cache");
        headers.insert(
            header::IF_NONE_MATCH,
            format!(r#""old", W/{}"#, tag.to_str().unwrap())
                .parse()
                .unwrap(),
        );
        let unchanged = thumbnail_response(vec![1, 2], &headers);
        assert_eq!(unchanged.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(&unchanged.headers()[header::ETAG], tag);
        assert!(to_bytes(unchanged.into_body(), 0).await.unwrap().is_empty());
        let replaced = thumbnail_response(vec![2, 1], &headers);
        assert_eq!(replaced.status(), StatusCode::OK);
        assert_ne!(&replaced.headers()[header::ETAG], tag);
    }

    fn image_bytes(format: ImageFormat) -> Vec<u8> {
        let image = if format == ImageFormat::Gif {
            image::DynamicImage::new_rgba8(4, 3)
        } else {
            image::DynamicImage::new_rgb8(4, 3)
        };
        let mut output = Cursor::new(Vec::new());
        image.write_to(&mut output, format).unwrap();
        output.into_inner()
    }

    fn colored_image(format: ImageFormat, width: u32, height: u32) -> Vec<u8> {
        let image = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            width,
            height,
            image::Rgb([40, 150, 210]),
        ));
        let mut output = Cursor::new(Vec::new());
        image.write_to(&mut output, format).unwrap();
        output.into_inner()
    }

    async fn stored_asset(pool: &MySqlPool, id: u64) -> Asset {
        Asset::from_row(
            sqlx::query(&crate::db::sql(&format!("{METADATA} WHERE m.id = ?")))
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap(),
        )
    }

    #[tokio::test]
    async fn upload_responses_support_inline_uploads_without_changing_library_redirects() {
        let assets = || {
            vec![UploadedAsset {
                url: format!("/uploads/{}/cover.png", "a".repeat(64)),
                name: "Cover & photo.png".into(),
                mime_type: "image/png",
            }]
        };
        let mut headers = HeaderMap::new();
        let response = upload_response(&headers, assets());
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response.headers()[header::LOCATION],
            "/ord-manage/media?uploaded=1"
        );

        headers.insert(header::ACCEPT, "application/json".parse().unwrap());
        let response = upload_response(&headers, assets());
        assert_eq!(response.status(), StatusCode::CREATED);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["assets"].as_array().unwrap().len(), 1);
        assert_eq!(json["assets"][0]["name"], "Cover & photo.png");
        assert_eq!(json["assets"][0]["url"], assets()[0].url);
        assert_eq!(json["assets"][0]["mime_type"], "image/png");
    }

    #[test]
    fn renamed_files_keep_safe_names_and_matching_extensions() {
        let name = normalized_filename("Beach hero.PNG").unwrap();
        assert_eq!(name, "Beach-hero.png");
        assert!(filename_matches_mime(&name, "image/png"));
        assert!(filename_matches_mime("image.jpeg", "image/jpeg"));
        assert!(!filename_matches_mime("image.html", "image/png"));
        assert!(!filename_matches_mime("image.jpg", "image/png"));
        for name in ["", "../image.png", "bad\0.png", "image"] {
            assert!(normalized_filename(name).is_err());
        }
        let long = format!("{}.png", "猫".repeat(176));
        let changed = with_extension(&long, "webp");
        assert_eq!(changed.chars().count(), 180);
        assert!(filename_matches_mime(
            &normalized_filename(&changed).unwrap(),
            "image/webp"
        ));
    }

    #[test]
    fn validates_images_files_names_and_alt_text() {
        for (name, format, mime) in [
            ("Summer photo.PNG", ImageFormat::Png, "image/png"),
            ("photo.jpg", ImageFormat::Jpeg, "image/jpeg"),
            ("photo.webp", ImageFormat::WebP, "image/webp"),
            ("photo.gif", ImageFormat::Gif, "image/gif"),
        ] {
            let bytes = image_bytes(format);
            let media = prepare_upload(name, bytes.clone(), Processing::Original).unwrap();
            assert_eq!(media.mime, mime);
            assert_eq!(media.data, bytes);
            assert_eq!((media.width, media.height), (Some(4), Some(3)));
            let thumb = image::load_from_memory(&media.thumbnail.unwrap()).unwrap();
            assert!(thumb.width() <= 360 && thumb.height() <= 240);
        }
        assert_eq!(
            prepare_upload(
                "Summer photo.png",
                image_bytes(ImageFormat::Png),
                Processing::Original
            )
            .unwrap()
            .filename,
            "Summer-photo.png"
        );
        assert!(
            prepare_upload(
                "notes.txt",
                b"Hello\nworld\t!".to_vec(),
                Processing::Original
            )
            .is_ok()
        );
        assert!(
            prepare_upload(
                "data.csv",
                b"name,value\nfirst,42".to_vec(),
                Processing::Original
            )
            .is_ok()
        );
        assert_eq!(
            prepare_upload(
                "guide.pdf",
                b"%PDF-1.4\nexample".to_vec(),
                Processing::Original
            )
            .unwrap()
            .mime,
            "application/pdf"
        );
        for (name, bytes) in [
            ("../../photo.png", image_bytes(ImageFormat::Png)),
            ("photo.jpg", image_bytes(ImageFormat::Png)),
            ("image.svg", b"<svg/>".to_vec()),
            ("page.html", b"<script>alert(1)</script>".to_vec()),
            ("guide.pdf", b"not a PDF".to_vec()),
            ("notes.txt", b"bad\0text".to_vec()),
            ("empty.txt", vec![]),
            ("large.txt", vec![b'a'; MAX_FILE + 1]),
        ] {
            assert!(
                prepare_upload(name, bytes, Processing::Original).is_err(),
                "{name}"
            );
        }
        assert!(valid_alt("A blue sky"));
        assert!(valid_alt(&"猫".repeat(500)));
        assert!(valid_alt(""));
        assert!(!valid_alt(&"x".repeat(501)));
        assert!(!valid_alt("bad\ntext"));
        assert!(valid_key(&"a".repeat(64)));
        assert!(!valid_key("../../secret"));
        assert!(!valid_key(&"A".repeat(64)));
        assert!(!super::super::permalinks::valid_pattern("/uploads/{slug}"));
        assert!(!super::super::permalinks::valid_pattern(
            "/ord-manage/media/{slug}"
        ));
    }

    #[test]
    fn compression_downscales_images_to_fit_and_never_touches_other_types() {
        // High-entropy pixels keep even the first JPEG encode above 8 KB, so
        // the scale/quality steps are guaranteed to downscale before fitting.
        let mut seed = 0x9e3779b9u32;
        let noise = image::RgbImage::from_fn(640, 480, |_, _| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            image::Rgb([(seed >> 24) as u8, (seed >> 16) as u8, (seed >> 8) as u8])
        });
        let mut png = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(noise)
            .write_to(&mut png, ImageFormat::Png)
            .unwrap();
        let prepared = compress_image("photo.png", png.get_ref(), 8000)
            .unwrap()
            .unwrap();
        assert_eq!(prepared.mime, "image/jpeg");
        assert_eq!(prepared.filename, "photo.jpg");
        assert!(prepared.data.len() <= 8000);
        assert!(prepared.width.unwrap() < 640);
        assert_eq!(
            image::guess_format(&prepared.data).unwrap(),
            ImageFormat::Jpeg
        );
        let decoded = image::load_from_memory(&prepared.data).unwrap();
        assert_eq!(
            (decoded.width(), decoded.height()),
            (prepared.width.unwrap(), prepared.height.unwrap())
        );
        assert!(prepared.thumbnail.is_some());
        // Only flat PNG/JPEG/WebP bytes are compressed — GIF keeps its frames.
        assert!(
            compress_image("anim.gif", &image_bytes(ImageFormat::Gif), 1)
                .unwrap()
                .is_none()
        );
        assert!(
            compress_image("notes.txt", b"hello".as_slice(), 1)
                .unwrap()
                .is_none()
        );
        // An impossible limit still reports failure instead of looping forever.
        assert!(
            compress_image("photo.png", png.get_ref(), 1)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn media_markup_escapes_names_alt_text_and_urls() {
        let mut asset = Asset {
            id: 4,
            key: "a".repeat(64),
            filename: "image.png".into(),
            name: "<script>alert(1)</script>.png".into(),
            mime: "image/png".into(),
            size: 500,
            width: Some(4),
            height: Some(3),
            alt: "\" onerror=\"alert(1)".into(),
        };
        let ctx = Context {
            user: User {
                id: 1,
                username: "test".into(),
                email: "test@example.com".into(),
                registered_at: String::new(),
                last_login_at: None,
            },
            workspace_id: 2,
            csrf: "test-token".into(),
        };
        let card = asset_card(&asset);
        let detail = detail_body(&asset, &ctx, "");
        assert!(!card.contains("<script>"));
        assert!(!detail.contains("<script>"));
        assert!(card.contains("&lt;script&gt;"));
        assert!(detail.contains("&quot; onerror=&quot;"));
        assert!(detail.contains("data-copy-media-url"));
        assert!(detail.contains("maxlength=\"500\""));
        assert!(detail.contains("name=\"filename\""));
        assert!(detail.contains("data-media-replace"));
        assert!(detail.contains("data-max-files=\"1\""));
        let payload = asset_payload(&asset);
        assert_eq!(payload["id"], 4);
        assert_eq!(payload["url"], asset.url());
        assert_eq!(
            payload["thumbnail_url"],
            "/uploads/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/thumbnail"
        );
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, "application/json".parse().unwrap());
        assert!(accepts_json(&headers));
        asset.mime = "application/pdf".into();
        assert!(!detail_body(&asset, &ctx, "").contains("data-media-replace"));
        assert!(upload_form(&ctx).contains("data-media-dropzone"));
        assert!(upload_form(&ctx).contains("<dialog "));
        assert!(upload_form(&ctx).contains("method=\"dialog\""));
        assert!(upload_form(&ctx).contains("data-media-preview"));
        assert!(upload_form(&ctx).contains(" multiple required"));
        assert!(upload_form(&ctx).contains("Files are public"));
        assert_eq!(size_label(1024), "1 KB");
    }

    async fn request(
        app: &Router,
        method: &str,
        path: &str,
        body: Vec<u8>,
        cookies: &str,
        content_type: &str,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::COOKIE, cookies)
                    .header(header::CONTENT_TYPE, content_type)
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = to_bytes(response.into_body(), (MAX_FILE + 65536) * 2)
            .await
            .unwrap()
            .to_vec();
        (status, headers, bytes)
    }

    fn cookie(headers: &HeaderMap, prefix: &str) -> String {
        headers
            .get_all(header::SET_COOKIE)
            .iter()
            .find_map(|value| {
                value
                    .to_str()
                    .ok()
                    .filter(|value| value.starts_with(prefix))
                    .map(|value| value.split(';').next().unwrap().to_owned())
            })
            .unwrap()
    }

    fn multipart(fields: &[(&str, &str)], name: &str, bytes: &[u8]) -> Vec<u8> {
        multipart_many(fields, &[(name, bytes)])
    }

    fn multipart_many(fields: &[(&str, &str)], files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        for (key, value) in fields {
            body.extend_from_slice(format!("--ORDMediaTestBoundary\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{value}\r\n").as_bytes());
        }
        for (name, bytes) in files {
            body.extend_from_slice(format!("--ORDMediaTestBoundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n").as_bytes());
            body.extend_from_slice(bytes);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(b"--ORDMediaTestBoundary--\r\n");
        body
    }

    async fn test_user(app: &Router, pool: &MySqlPool) -> (u64, u64, String, String) {
        let name = format!("med_{}", &super::super::new_token()[..16]);
        let body = serde_json::json!({"username":name,"email":format!("{name}@example.test"),"password":"long-media-test-password"}).to_string();
        assert_eq!(
            request(
                app,
                "POST",
                "/ord-manage/auth/register",
                body.into_bytes(),
                "",
                "application/json"
            )
            .await
            .0,
            StatusCode::CREATED
        );
        let login = serde_json::json!({"identifier":name,"password":"long-media-test-password"})
            .to_string();
        let (_, headers, _) = request(
            app,
            "POST",
            "/ord-manage/auth/login",
            login.into_bytes(),
            "",
            "application/json",
        )
        .await;
        let session = cookie(&headers, "ord_session=");
        let user: u64 =
            sqlx::query_scalar(&crate::db::sql("SELECT id FROM users WHERE username = ?"))
                .bind(&name)
                .fetch_one(pool)
                .await
                .unwrap();
        let site = sqlx::query(&crate::db::sql("INSERT INTO workspaces (owner_id, domain, site_title, timezone, site_language, created_at) VALUES (?, ?, 'Media test', 'UTC', 'en', UTC_TIMESTAMP())"))
            .bind(user).bind(format!("{name}.example.test")).execute(pool).await.unwrap().last_insert_id();
        sqlx::query(&crate::db::sql(
            "UPDATE users SET current_workspace_id = ? WHERE id = ?",
        ))
        .bind(site)
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
        let (status, headers, body) =
            request(app, "GET", "/ord-manage/media", vec![], &session, "").await;
        assert_eq!(status, StatusCode::OK);
        let csrf_cookie = cookie(&headers, "__Host-ord_csrf=");
        let csrf = csrf_cookie.split_once('=').unwrap().1.to_owned();
        assert!(
            String::from_utf8_lossy(&body).contains(&format!("name=\"csrf\" value=\"{csrf}\""))
        );
        (user, site, format!("{session}; {csrf_cookie}"), csrf)
    }

    #[test]
    fn avif_is_opt_in_and_skips_non_photos() {
        for (name, format) in [
            ("store.png", ImageFormat::Png),
            ("store.jpg", ImageFormat::Jpeg),
            ("store.webp", ImageFormat::WebP),
        ] {
            let bytes = colored_image(format, 32, 24);
            let image = prepare_upload(name, bytes, Processing::Avif).unwrap();
            assert_eq!(image.filename, "store.avif");
            assert!(filename_matches_mime(&image.filename, image.mime));
            assert_eq!(image::guess_format(&image.data).unwrap(), ImageFormat::Avif);
            assert_eq!(
                image::guess_format(image.thumbnail.as_ref().unwrap()).unwrap(),
                ImageFormat::Png
            );
            assert_eq!(image.previews.len(), 4);
        }
        for (name, bytes) in [
            ("animated.gif", image_bytes(ImageFormat::Gif)),
            ("notes.txt", b"Keep me".to_vec()),
        ] {
            let item = prepare_upload(name, bytes.clone(), Processing::Avif).unwrap();
            assert_eq!(item.filename, name);
            assert_eq!(item.data, bytes);
            assert!(item.previews.is_empty());
        }
    }

    #[tokio::test]
    #[ignore = "requires a dedicated MySQL database in TEST_DATABASE_URL"]
    async fn mysql_media_avif_converts_new_and_existing_with_aliases_and_previews() {
        let pool = MySqlPoolOptions::new()
            .connect(&std::env::var("TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        super::super::initialize(&pool).await.unwrap();
        let app = super::super::router(pool.clone(), true).await.unwrap();
        let (_, site, cookies, csrf) = test_user(&app, &pool).await;
        let (_, other, other_cookies, other_csrf) = test_user(&app, &pool).await;
        let form = "application/x-www-form-urlencoded";
        let upload_type = "multipart/form-data; boundary=ORDMediaTestBoundary";
        let photo = colored_image(ImageFormat::Jpeg, 48, 32);
        for opt_in in [false, true] {
            let site_str = site.to_string();
            let mut fields = vec![
                ("csrf", csrf.as_str()),
                ("workspace_id", site_str.as_str()),
                ("alt_text", "Winkel"),
            ];
            if opt_in {
                fields.push(("avif", "1"));
            }
            let upload = multipart(&fields, "Winkel foto.jpg", &photo);
            assert_eq!(
                request(
                    &app,
                    "POST",
                    "/ord-manage/media/upload",
                    upload,
                    &cookies,
                    upload_type
                )
                .await
                .0,
                StatusCode::SEE_OTHER
            );
            let id: u64 = sqlx::query_scalar(&crate::db::sql(
                "SELECT id FROM media_assets WHERE workspace_id = ? ORDER BY id DESC LIMIT 1",
            ))
            .bind(site)
            .fetch_one(&pool)
            .await
            .unwrap();
            let initial = stored_asset(&pool, id).await;
            let path = format!("/ord-manage/media/{id}/avif");
            let body = format!("csrf={csrf}&workspace_id={site}").into_bytes();
            if !opt_in {
                assert_eq!(initial.mime, "image/jpeg");
                let (_, _, html) =
                    request(&app, "GET", "/ord-manage/media", vec![], &cookies, "").await;
                let html = String::from_utf8(html).unwrap();
                assert!(html.contains(&format!(r#"data-avif-id="{id}""#)));
                assert!(html.contains(r#"name="avif""#));
                assert_eq!(
                    request(
                        &app,
                        "POST",
                        &path,
                        format!("csrf={other_csrf}&workspace_id={other}").into_bytes(),
                        &other_cookies,
                        form
                    )
                    .await
                    .0,
                    StatusCode::NOT_FOUND
                );
                assert_eq!(
                    request(&app, "POST", &path, vec![], &cookies, form).await.0,
                    StatusCode::FORBIDDEN
                );
                let (status, _, json) =
                    request(&app, "POST", &path, body.clone(), &cookies, form).await;
                assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&json));
                assert_eq!(json, br#"{"converted":true}"#);
                let (status, headers, _) =
                    request(&app, "GET", &initial.url(), vec![], "", "").await;
                assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
                assert_eq!(
                    headers[header::LOCATION],
                    stored_asset(&pool, id).await.url()
                );
            }
            let asset = stored_asset(&pool, id).await;
            assert_eq!(asset.name, "Winkel foto.avif");
            assert_eq!(asset.alt, "Winkel");
            assert_eq!(asset.mime, "image/avif");
            let cached: i64 = sqlx::query_scalar(&crate::db::sql(
                "SELECT COUNT(*) FROM media_previews WHERE media_id=?",
            ))
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(cached, 4);
            for path in [asset.url(), format!("/uploads/{}/preview/384", asset.key)] {
                let (status, headers, bytes) = request(&app, "GET", &path, vec![], "", "").await;
                assert_eq!(status, StatusCode::OK);
                assert_eq!(headers[header::CONTENT_TYPE], "image/avif");
                assert_eq!(image::guess_format(&bytes).unwrap(), ImageFormat::Avif);
            }
            assert_eq!(
                request(&app, "POST", &path, body, &cookies, form).await.2,
                br#"{"converted":false}"#
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires a dedicated MySQL database in TEST_DATABASE_URL"]
    async fn mysql_media_missing_alt_is_workspace_scoped_and_never_overwrites() {
        let pool = MySqlPoolOptions::new()
            .connect(&std::env::var("TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        super::super::initialize(&pool).await.unwrap();
        let app = super::super::router(pool.clone(), true).await.unwrap();
        let (_, site, cookies, csrf) = test_user(&app, &pool).await;
        let (_, other, other_cookies, other_csrf) = test_user(&app, &pool).await;
        let form = "application/x-www-form-urlencoded";
        let upload = multipart_many(
            &[("csrf", &csrf), ("workspace_id", &site.to_string())],
            &[
                ("store.png", &image_bytes(ImageFormat::Png)),
                ("notes.txt", b"notes"),
                ("tree.png", &image_bytes(ImageFormat::Png)),
            ],
        );
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/media/upload",
                upload,
                &cookies,
                "multipart/form-data; boundary=ORDMediaTestBoundary"
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        let rows = sqlx::query(&crate::db::sql("SELECT id, SHA2(thumbnail, 256) AS digest FROM media_assets WHERE workspace_id = ? AND thumbnail IS NOT NULL ORDER BY id"))
            .bind(site).fetch_all(&pool).await.unwrap();
        let id = rows[0].get::<u64, _>("id");
        let second = rows[1].get::<u64, _>("id");
        let hash = rows[0].get::<&str, _>("digest");
        sqlx::query(&crate::db::sql(
            "UPDATE media_assets SET alt_text = 'Tree' WHERE id = ?",
        ))
        .bind(second)
        .execute(&pool)
        .await
        .unwrap();
        let url = "/ord-manage/media?filter=missing-alt";
        let (_, _, html) = request(&app, "GET", url, vec![], &cookies, "").await;
        let html = String::from_utf8(html).unwrap();
        assert!(html.contains("Missing alt text (1)") && html.contains("Generate with Ord AI"));
        assert!(
            html.contains("store.png") && !html.contains("notes.txt") && !html.contains("tree.png")
        );
        let preview = "/ord-manage/media/alt/preview";
        let body = format!("csrf={csrf}&workspace_id={site}&media_{id}=1");
        // Plugin inactive: the route must not call OpenAI.
        assert_eq!(
            request(&app, "POST", preview, body.into_bytes(), &cookies, form)
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        let save = "/ord-manage/media/alt/save";
        let alt = format!("alt_{id}=Winkel&version_{id}={hash}");
        let hidden = format!("csrf={csrf}&workspace_id={site}");
        for (fields, session, status) in [
            (
                format!("workspace_id={site}&{alt}"),
                &cookies,
                StatusCode::FORBIDDEN,
            ),
            (
                format!("csrf={other_csrf}&workspace_id={other}&{alt}"),
                &other_cookies,
                StatusCode::CONFLICT,
            ),
            (
                format!("{hidden}&alt_{id}=New&version_{id}=changed"),
                &cookies,
                StatusCode::CONFLICT,
            ),
            (
                format!("{hidden}&{alt}&alt_{second}=Changed&version_{second}={hash}"),
                &cookies,
                StatusCode::CONFLICT,
            ),
            (format!("{hidden}&{alt}"), &cookies, StatusCode::SEE_OTHER),
            (format!("{hidden}&{alt}"), &cookies, StatusCode::CONFLICT),
        ] {
            assert_eq!(
                request(&app, "POST", save, fields.into_bytes(), session, form)
                    .await
                    .0,
                status
            );
        }
        assert_eq!(stored_asset(&pool, id).await.alt, "Winkel");
        assert_eq!(stored_asset(&pool, second).await.alt, "Tree");
        let (_, _, html) = request(&app, "GET", url, vec![], &cookies, "").await;
        assert!(
            String::from_utf8(html)
                .unwrap()
                .contains("Missing alt text (0)")
        );
    }

    #[tokio::test]
    #[ignore = "requires a dedicated MySQL database in TEST_DATABASE_URL"]
    async fn mysql_media_rename_replace_and_old_urls() {
        let pool = MySqlPoolOptions::new()
            .connect(&std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required"))
            .await
            .unwrap();
        super::super::initialize(&pool).await.unwrap();
        let app = super::super::router(pool.clone(), true).await.unwrap();
        let (alice, site, cookies, csrf) = test_user(&app, &pool).await;
        let (bob, bob_site, bob_cookies, bob_csrf) = test_user(&app, &pool).await;
        let site_string = site.to_string();
        let fields = [
            ("csrf", csrf.as_str()),
            ("workspace_id", site_string.as_str()),
        ];
        let upload_fields = [
            ("csrf", csrf.as_str()),
            ("workspace_id", site_string.as_str()),
            ("alt_text", "Original alt"),
        ];
        let multipart_type = "multipart/form-data; boundary=ORDMediaTestBoundary";
        let form_type = "application/x-www-form-urlencoded";
        let original = image_bytes(ImageFormat::Png);
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/media/upload",
                multipart(&upload_fields, "Original picture.png", &original),
                &cookies,
                multipart_type
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        let id: u64 = sqlx::query_scalar(&crate::db::sql(
            "SELECT id FROM media_assets WHERE workspace_id = ? ORDER BY id DESC LIMIT 1",
        ))
        .bind(site)
        .fetch_one(&pool)
        .await
        .unwrap();
        let initial = stored_asset(&pool, id).await;
        let original_url = initial.url();
        let detail_path = format!("/ord-manage/media/{id}");
        let replace_path = format!("/ord-manage/media/{id}/replace");
        let thumb_url = format!("/uploads/{}/thumbnail", initial.key);
        let profile_url = format!("/uploads/{}/preview/1152", initial.key);
        let (_, profile_headers, initial_profile) =
            request(&app, "GET", &profile_url, vec![], "", "").await;
        assert!(image::load_from_memory(&initial_profile).is_ok());
        let cached_previews = || async {
            sqlx::query_scalar::<_, i64>(&crate::db::sql(
                "SELECT COUNT(*) FROM media_previews WHERE media_id = ?",
            ))
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        assert_eq!(cached_previews().await, 1);
        let recheck_profile = Request::builder()
            .uri(&profile_url)
            .header(header::IF_NONE_MATCH, &profile_headers[header::ETAG])
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(recheck_profile).await.unwrap().status(),
            StatusCode::NOT_MODIFIED
        );
        let invalid = format!("/uploads/{}/preview/9999", initial.key);
        assert_eq!(
            request(&app, "GET", &invalid, vec![], "", "").await.0,
            StatusCode::NOT_FOUND
        );
        let (_, headers, initial_thumb) = request(&app, "GET", &thumb_url, vec![], "", "").await;
        assert_eq!(headers[header::CACHE_CONTROL], "private, no-cache");
        let recheck = Request::builder()
            .uri(&thumb_url)
            .header(header::IF_NONE_MATCH, &headers[header::ETAG])
            .body(Body::empty())
            .unwrap();
        let cached = app.clone().oneshot(recheck).await.unwrap();
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(cached.headers()[header::CACHE_CONTROL], "private, no-cache");
        let bob_form = format!("csrf={bob_csrf}&workspace_id={bob_site}&filename=stolen.png");
        assert_eq!(
            request(
                &app,
                "POST",
                &detail_path,
                bob_form.into_bytes(),
                &bob_cookies,
                form_type
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        let bob_site_string = bob_site.to_string();
        let bob_fields = [
            ("csrf", bob_csrf.as_str()),
            ("workspace_id", bob_site_string.as_str()),
        ];
        assert_eq!(
            request(
                &app,
                "POST",
                &replace_path,
                multipart(&bob_fields, "new.png", &original),
                &bob_cookies,
                multipart_type
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &detail_path,
                format!("workspace_id={site}&filename=bad.png").into_bytes(),
                &cookies,
                form_type
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        for filename in ["..%2Fbad.png", "bad.html", "", "bad%00.png"] {
            let body = format!("csrf={csrf}&workspace_id={site}&filename={filename}");
            assert_eq!(
                request(
                    &app,
                    "POST",
                    &detail_path,
                    body.into_bytes(),
                    &cookies,
                    form_type
                )
                .await
                .0,
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(stored_asset(&pool, id).await.url(), original_url);
        let rename = format!("csrf={csrf}&workspace_id={site}&filename=Beach+hero.png");
        let (status, headers, _) = request(
            &app,
            "POST",
            &detail_path,
            rename.into_bytes(),
            &cookies,
            form_type,
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers[header::LOCATION], format!("{detail_path}?saved=1"));
        let renamed = stored_asset(&pool, id).await;
        assert_eq!(renamed.name, "Beach hero.png");
        assert_eq!(renamed.alt, "Original alt");
        assert_eq!(renamed.key, initial.key);
        let renamed_url = renamed.url();
        assert_ne!(renamed_url, original_url);
        let (status, headers, _) = request(&app, "GET", &original_url, vec![], "", "").await;
        assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(headers[header::LOCATION], renamed_url);
        assert_eq!(
            request(&app, "GET", &renamed_url, vec![], "", "").await.2,
            original
        );
        assert_eq!(
            request(
                &app,
                "GET",
                &format!("/uploads/{}/unknown.png", initial.key),
                vec![],
                "",
                ""
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        let replacement = colored_image(ImageFormat::Png, 8, 6);
        let mut bad_csrf = fields;
        bad_csrf[0].1 = "wrong";
        assert_eq!(
            request(
                &app,
                "POST",
                &replace_path,
                multipart(&bad_csrf, "new.png", &replacement),
                &cookies,
                multipart_type
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let (status, headers, _) = request(
            &app,
            "POST",
            &replace_path,
            multipart(&fields, "different-name.png", &replacement),
            &cookies,
            multipart_type,
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            headers[header::LOCATION],
            format!("{detail_path}?replaced=1")
        );
        let updated = stored_asset(&pool, id).await;
        assert_eq!(updated.url(), renamed_url);
        assert_eq!(updated.name, "Beach hero.png");
        assert_eq!(updated.alt, "Original alt");
        assert_eq!((updated.width, updated.height), (Some(8), Some(6)));
        let (status, headers, bytes) = request(&app, "GET", &renamed_url, vec![], "", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, replacement);
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(cached_previews().await, 0);
        let new_thumb = request(&app, "GET", &thumb_url, vec![], "", "").await.2;
        let (_, _, new_profile) = request(&app, "GET", &profile_url, vec![], "", "").await;
        assert_ne!(initial_profile, new_profile);
        assert_eq!(image::load_from_memory(&new_profile).unwrap().width(), 8);
        assert_ne!(initial_thumb, new_thumb);
        assert!(image::load_from_memory(&new_thumb).is_ok());
        for (name, bytes) in [
            ("invalid.png", b"not an image".as_slice()),
            ("file.pdf", b"%PDF-1.4\nexample".as_slice()),
            ("image.svg", b"<svg/>".as_slice()),
        ] {
            assert_eq!(
                request(
                    &app,
                    "POST",
                    &replace_path,
                    multipart(&fields, name, bytes),
                    &cookies,
                    multipart_type
                )
                .await
                .0,
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(
            request(
                &app,
                "POST",
                &replace_path,
                multipart_many(&fields, &[("one.png", &original), ("two.png", &original)]),
                &cookies,
                multipart_type
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &replace_path,
                multipart(&upload_fields, "new.png", &original),
                &cookies,
                multipart_type
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &replace_path,
                multipart(&fields, "huge.png", &vec![b'x'; MAX_FILE + 1]),
                &cookies,
                multipart_type
            )
            .await
            .0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(
            request(&app, "GET", &renamed_url, vec![], "", "").await.2,
            replacement
        );
        let second_site = sqlx::query(&crate::db::sql("INSERT INTO workspaces (owner_id, domain, site_title, timezone, site_language, created_at) VALUES (?, ?, 'Replacement isolation', 'UTC', 'en', UTC_TIMESTAMP())"))
            .bind(alice).bind(format!("replacement-{alice}.example.test")).execute(&pool).await.unwrap().last_insert_id();
        request(
            &app,
            "GET",
            &format!("/ord-manage/workspaces/{second_site}"),
            vec![],
            &cookies,
            "",
        )
        .await;
        let second_site_string = second_site.to_string();
        let wrong_fields = [
            ("csrf", csrf.as_str()),
            ("workspace_id", second_site_string.as_str()),
        ];
        assert_eq!(
            request(
                &app,
                "POST",
                &replace_path,
                multipart(&wrong_fields, "new.png", &original),
                &cookies,
                multipart_type
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        let wrong_rename = format!("csrf={csrf}&workspace_id={second_site}&filename=wrong.png");
        assert_eq!(
            request(
                &app,
                "POST",
                &detail_path,
                wrong_rename.into_bytes(),
                &cookies,
                form_type
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        request(
            &app,
            "GET",
            &format!("/ord-manage/workspaces/{site}"),
            vec![],
            &cookies,
            "",
        )
        .await;
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/media/upload",
                multipart(&fields, "quota.txt", b"quota"),
                &cookies,
                multipart_type
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        let quota_id: u64 = sqlx::query_scalar(&crate::db::sql("SELECT id FROM media_assets WHERE workspace_id = ? AND id <> ? ORDER BY id DESC LIMIT 1"))
            .bind(site).bind(id).fetch_one(&pool).await.unwrap();
        assert_eq!(
            request(
                &app,
                "POST",
                &format!("/ord-manage/media/{quota_id}/replace"),
                multipart(&fields, "new.png", &original),
                &cookies,
                multipart_type
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        sqlx::query(&crate::db::sql(
            "UPDATE media_assets SET byte_size = ? WHERE id = ?",
        ))
        .bind(MAX_ACCOUNT)
        .bind(quota_id)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            request(
                &app,
                "POST",
                &replace_path,
                multipart(&fields, "new.png", &original),
                &cookies,
                multipart_type
            )
            .await
            .0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(
            request(&app, "GET", &renamed_url, vec![], "", "").await.2,
            replacement
        );
        let jpeg = colored_image(ImageFormat::Jpeg, 12, 7);
        let prepared = prepare_upload("new.jpg", jpeg.clone(), Processing::Original).unwrap();
        let cost = prepared.data.len() as u64 + prepared.thumbnail.unwrap().len() as u64;
        sqlx::query(&crate::db::sql(
            "UPDATE media_assets SET byte_size = ? WHERE id = ?",
        ))
        .bind(MAX_ACCOUNT - cost)
        .bind(quota_id)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            request(
                &app,
                "POST",
                &replace_path,
                multipart(&fields, "new.jpg", &jpeg),
                &cookies,
                multipart_type
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        let final_asset = stored_asset(&pool, id).await;
        assert_eq!(final_asset.name, "Beach hero.jpg");
        assert_eq!(final_asset.alt, "Original alt");
        assert_eq!((final_asset.width, final_asset.height), (Some(12), Some(7)));
        let final_url = final_asset.url();
        for old_url in [&original_url, &renamed_url] {
            let (status, headers, _) = request(&app, "GET", old_url, vec![], "", "").await;
            assert_eq!(status, StatusCode::TEMPORARY_REDIRECT);
            assert_eq!(headers[header::LOCATION], final_url);
        }
        let (status, headers, bytes) = request(&app, "GET", &final_url, vec![], "", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "image/jpeg");
        assert_eq!(bytes, jpeg);
        let delete = format!("csrf={csrf}&workspace_id={site}&confirm=delete");
        assert_eq!(
            request(
                &app,
                "POST",
                &format!("{detail_path}/delete"),
                delete.into_bytes(),
                &cookies,
                form_type
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        for url in [
            &original_url,
            &renamed_url,
            &final_url,
            &thumb_url,
            &profile_url,
        ] {
            assert_eq!(
                request(&app, "GET", url, vec![], "", "").await.0,
                StatusCode::NOT_FOUND
            );
        }
        assert_eq!(cached_previews().await, 0);
        let aliases: i64 = sqlx::query_scalar(&crate::db::sql(
            "SELECT COUNT(*) FROM media_filenames WHERE media_id = ?",
        ))
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(aliases, 0);
        for user in [alice, bob] {
            sqlx::query(&crate::db::sql("DELETE FROM users WHERE id = ?"))
                .bind(user)
                .execute(&pool)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    #[ignore = "requires a dedicated MySQL database in TEST_DATABASE_URL"]
    async fn mysql_media_batches_are_atomic_and_return_to_library() {
        let pool = MySqlPoolOptions::new()
            .connect(&std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required"))
            .await
            .unwrap();
        super::super::initialize(&pool).await.unwrap();
        let app = super::super::router(pool.clone(), true).await.unwrap();
        let (user, site, cookies, csrf) = test_user(&app, &pool).await;
        let site_string = site.to_string();
        let fields = [
            ("csrf", csrf.as_str()),
            ("workspace_id", site_string.as_str()),
            ("alt_text", "Batch alt"),
        ];
        let content_type = "multipart/form-data; boundary=ORDMediaTestBoundary";
        let png = image_bytes(ImageFormat::Png);
        let invalid = [
            ("first.png", png.as_slice()),
            ("invalid.png", b"not an image".as_slice()),
        ];
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/media/upload",
                multipart_many(&fields, &invalid),
                &cookies,
                content_type
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        let too_many: Vec<_> = (0..=MAX_FILES)
            .map(|_| ("image.png", png.as_slice()))
            .collect();
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/media/upload",
                multipart_many(&fields, &too_many),
                &cookies,
                content_type
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/media/upload",
                multipart_many(&fields, &[]),
                &cookies,
                content_type
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        let count: i64 = sqlx::query_scalar(&crate::db::sql(
            "SELECT COUNT(*) FROM media_assets WHERE workspace_id = ?",
        ))
        .bind(site)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 0);
        let files = [
            ("first.png", png.as_slice()),
            ("second.png", png.as_slice()),
        ];
        let (status, headers, _) = request(
            &app,
            "POST",
            "/ord-manage/media/upload",
            multipart_many(&fields, &files),
            &cookies,
            content_type,
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers[header::LOCATION], "/ord-manage/media?uploaded=2");
        let count: i64 = sqlx::query_scalar(&crate::db::sql(
            "SELECT COUNT(*) FROM media_assets WHERE workspace_id = ? AND alt_text = 'Batch alt'",
        ))
        .bind(site)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 2);
        let (status, _, body) = request(
            &app,
            "GET",
            "/ord-manage/media?uploaded=2",
            vec![],
            &cookies,
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let html = String::from_utf8_lossy(&body);
        assert!(html.contains("2 files uploaded."));
        assert!(html.contains("first.png") && html.contains("second.png"));
        assert_eq!(html.matches("/thumbnail\"").count(), 2);
        let cost: u64 = sqlx::query_scalar(&crate::db::sql("SELECT CAST(byte_size + OCTET_LENGTH(thumbnail) AS UNSIGNED) FROM media_assets WHERE workspace_id = ? LIMIT 1"))
            .bind(site).fetch_one(&pool).await.unwrap();
        sqlx::query(&crate::db::sql("UPDATE media_assets SET byte_size = byte_size + ? WHERE workspace_id = ? ORDER BY id LIMIT 1"))
            .bind(MAX_ACCOUNT - 3 * cost).bind(site).execute(&pool).await.unwrap();
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/media/upload",
                multipart_many(&fields, &files),
                &cookies,
                content_type
            )
            .await
            .0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        let count: i64 = sqlx::query_scalar(&crate::db::sql(
            "SELECT COUNT(*) FROM media_assets WHERE workspace_id = ?",
        ))
        .bind(site)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 2);
        sqlx::query(&crate::db::sql("DELETE FROM users WHERE id = ?"))
            .bind(user)
            .execute(&pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires a dedicated MySQL database in TEST_DATABASE_URL"]
    async fn mysql_media_upload_download_edit_and_workspace_isolation() {
        let pool = MySqlPoolOptions::new()
            .connect(&std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL required"))
            .await
            .unwrap();
        super::super::initialize(&pool).await.unwrap();
        let app = super::super::router(pool.clone(), true).await.unwrap();
        let upload_type = "multipart/form-data; boundary=ORDMediaTestBoundary";
        let form_type = "application/x-www-form-urlencoded";
        assert_eq!(
            request(&app, "GET", "/ord-manage/media", vec![], "", "")
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        let (alice, site, cookies, csrf) = test_user(&app, &pool).await;
        let (bob, bob_site, bob_cookies, bob_csrf) = test_user(&app, &pool).await;
        let site_string = site.to_string();
        let fields = [
            ("csrf", csrf.as_str()),
            ("workspace_id", site_string.as_str()),
            ("alt_text", "Blue sky"),
        ];
        let png = image_bytes(ImageFormat::Png);
        let upload = multipart(&fields, "Summer photo.png", &png);
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/media/upload",
                upload.clone(),
                "",
                upload_type
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        let mut missing_csrf = fields;
        missing_csrf[0].1 = "wrong";
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/media/upload",
                multipart(&missing_csrf, "photo.png", &png),
                &cookies,
                upload_type
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let (status, headers, _) = request(
            &app,
            "POST",
            "/ord-manage/media/upload",
            upload,
            &cookies,
            upload_type,
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers[header::LOCATION], "/ord-manage/media?uploaded=1");
        let id: u64 = sqlx::query_scalar(&crate::db::sql(
            "SELECT id FROM media_assets WHERE workspace_id = ? ORDER BY id DESC LIMIT 1",
        ))
        .bind(site)
        .fetch_one(&pool)
        .await
        .unwrap();
        let detail = format!("/ord-manage/media/{id}");
        let row =
            sqlx::query(&crate::db::sql("SELECT CAST(public_key AS CHAR CHARACTER SET utf8mb4) AS public_key, filename, alt_text FROM media_assets WHERE id = ?"))
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let key: String = row.get("public_key");
        assert_eq!(row.get::<String, _>("alt_text"), "Blue sky");
        let url = format!("/uploads/{key}/{}", row.get::<String, _>("filename"));
        let thumb = format!("/uploads/{key}/thumbnail");
        let picker_url = format!("/ord-manage/media/picker?workspace_id={site}&q=Summer");
        let (status, _, bytes) = request(&app, "GET", &picker_url, vec![], &cookies, "").await;
        assert_eq!(status, StatusCode::OK);
        let picker: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(picker["assets"].as_array().unwrap().len(), 1);
        assert_eq!(picker["assets"][0]["id"], id);
        assert_eq!(picker["assets"][0]["url"], url);
        assert_eq!(picker["assets"][0]["thumbnail_url"], thumb);
        assert_eq!(picker["assets"][0]["alt_text"], "Blue sky");
        assert_eq!(picker["has_more"], false);
        assert_eq!(
            request(&app, "GET", &picker_url, vec![], &bob_cookies, "")
                .await
                .0,
            StatusCode::CONFLICT
        );
        let (_, _, bytes) = request(
            &app,
            "GET",
            &format!("/ord-manage/media/picker?workspace_id={bob_site}"),
            vec![],
            &bob_cookies,
            "",
        )
        .await;
        let picker: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(picker["assets"].as_array().unwrap().is_empty());
        let (_, _, bytes) = request(
            &app,
            "GET",
            &format!("/ord-manage/media/picker?workspace_id={site}&q=%25"),
            vec![],
            &cookies,
            "",
        )
        .await;
        let picker: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(picker["assets"].as_array().unwrap().is_empty());
        let (status, headers, bytes) = request(&app, "GET", &url, vec![], "", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, png);
        assert_eq!(headers[header::CONTENT_TYPE], "image/png");
        assert!(
            headers[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .starts_with("inline;")
        );
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert!(!headers.contains_key(header::SET_COOKIE));
        assert_eq!(
            request(&app, "GET", &thumb, vec![], "", "").await.0,
            StatusCode::OK
        );
        assert_eq!(
            request(
                &app,
                "GET",
                &format!("/uploads/{key}/wrong.png"),
                vec![],
                "",
                ""
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(&app, "GET", "/uploads/bad/file.png", vec![], "", "")
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        let (_, _, body) = request(&app, "GET", "/ord-manage/media", vec![], &cookies, "").await;
        assert!(String::from_utf8_lossy(&body).contains("Summer photo.png"));
        // The unused filter lists files not referenced by workspace content.
        let (_, _, body) = request(
            &app,
            "GET",
            "/ord-manage/media?filter=unused",
            vec![],
            &cookies,
            "",
        )
        .await;
        let html = String::from_utf8_lossy(&body);
        assert!(html.contains("Summer photo.png"));
        assert!(html.contains("Unused files (1)"));
        assert!(html.contains("Unused media"));
        // A reference inside entry data keeps the file out of the list.
        let collection = sqlx::query(&crate::db::sql(
            "INSERT INTO content_types (workspace_id, name, slug, description, permalink_pattern, created_at) VALUES (?, 'Articles', 'articles', '', '/articles/{slug}', UTC_TIMESTAMP())",
        )).bind(site).execute(&pool).await.unwrap().last_insert_id();
        sqlx::query(&crate::db::sql(
            "INSERT INTO content_entries (content_type_id, title, slug, status, data, created_at, updated_at) VALUES (?, 'Uses photo', 'uses-photo', 'draft', ?, UTC_TIMESTAMP(), UTC_TIMESTAMP())",
        )).bind(collection).bind(format!(r#"{{"hero":"{url}"}}"#)).execute(&pool).await.unwrap();
        let (_, _, body) = request(
            &app,
            "GET",
            "/ord-manage/media?filter=unused",
            vec![],
            &cookies,
            "",
        )
        .await;
        let html = String::from_utf8_lossy(&body);
        assert!(!html.contains("Summer photo.png"));
        assert!(html.contains("Unused files (0)"));
        assert!(html.contains("Everything is in use."));
        sqlx::query(&crate::db::sql(
            "DELETE FROM content_entries WHERE content_type_id = ?",
        ))
        .bind(collection)
        .execute(&pool)
        .await
        .unwrap();
        let (_, _, body) =
            request(&app, "GET", "/ord-manage/media", vec![], &bob_cookies, "").await;
        assert!(!String::from_utf8_lossy(&body).contains("Summer photo.png"));
        let bob_form = format!("csrf={bob_csrf}&workspace_id={bob_site}&alt_text=stolen");
        for path in [&detail, &format!("{detail}/delete")] {
            assert_eq!(
                request(&app, "GET", path, vec![], &bob_cookies, "").await.0,
                StatusCode::NOT_FOUND
            );
        }
        assert_eq!(
            request(
                &app,
                "POST",
                &detail,
                bob_form.into_bytes(),
                &bob_cookies,
                form_type
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        let bob_delete = format!("csrf={bob_csrf}&workspace_id={bob_site}&confirm=delete");
        assert_eq!(
            request(
                &app,
                "POST",
                &format!("{detail}/delete"),
                bob_delete.into_bytes(),
                &bob_cookies,
                form_type
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        let update =
            format!("csrf={csrf}&workspace_id={site}&alt_text=%22%20onerror%3D%22alert%281%29");
        assert_eq!(
            request(
                &app,
                "POST",
                &detail,
                update.into_bytes(),
                &cookies,
                form_type
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        let (_, _, body) = request(&app, "GET", &detail, vec![], &cookies, "").await;
        let html = String::from_utf8_lossy(&body);
        assert!(html.contains("&quot; onerror=&quot;"));
        assert!(html.contains(&url));
        let invalid_alt = format!(
            "csrf={csrf}&workspace_id={site}&alt_text={}",
            "x".repeat(501)
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &detail,
                invalid_alt.into_bytes(),
                &cookies,
                form_type
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        let unicode_alt = format!(
            "csrf={csrf}&workspace_id={site}&alt_text={}",
            "%E7%8C%AB".repeat(500)
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &detail,
                unicode_alt.into_bytes(),
                &cookies,
                form_type
            )
            .await
            .0,
            StatusCode::SEE_OTHER
        );
        let stored_alt: String = sqlx::query_scalar(&crate::db::sql(
            "SELECT alt_text FROM media_assets WHERE id = ?",
        ))
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored_alt, "猫".repeat(500));
        for (name, data) in [
            ("bad.png", b"not an image".to_vec()),
            ("image.svg", b"<svg/>".to_vec()),
            ("../bad.txt", b"bad".to_vec()),
        ] {
            assert_eq!(
                request(
                    &app,
                    "POST",
                    "/ord-manage/media/upload",
                    multipart(&fields, name, &data),
                    &cookies,
                    upload_type
                )
                .await
                .0,
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/media/upload",
                multipart(&fields, "huge.txt", &vec![b'a'; MAX_FILE + 1]),
                &cookies,
                upload_type
            )
            .await
            .0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        let mut pdf = b"%PDF-1.4\n".to_vec();
        pdf.extend_from_slice(&vec![b'x'; 6000]);
        let (_, headers, _) = request(
            &app,
            "POST",
            "/ord-manage/media/upload",
            multipart(&fields, "guide.pdf", &pdf),
            &cookies,
            upload_type,
        )
        .await;
        assert_eq!(headers[header::LOCATION], "/ord-manage/media?uploaded=1");
        let pdf_id: u64 = sqlx::query_scalar(&crate::db::sql("SELECT id FROM media_assets WHERE workspace_id = ? AND original_name = 'guide.pdf' ORDER BY id DESC LIMIT 1"))
            .bind(site).fetch_one(&pool).await.unwrap();
        let pdf_key: String = sqlx::query_scalar(&crate::db::sql(
            "SELECT CAST(public_key AS CHAR CHARACTER SET utf8mb4) FROM media_assets WHERE id = ?",
        ))
        .bind(pdf_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let pdf_url = format!("/uploads/{pdf_key}/guide.pdf");
        let (status, headers, bytes) = request(&app, "GET", &pdf_url, vec![], "", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes, pdf);
        assert!(
            headers[header::CONTENT_DISPOSITION]
                .to_str()
                .unwrap()
                .starts_with("attachment;")
        );
        assert_eq!(
            request(
                &app,
                "GET",
                &format!("/uploads/{pdf_key}/thumbnail"),
                vec![],
                "",
                ""
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        let second_site = sqlx::query(&crate::db::sql("INSERT INTO workspaces (owner_id, domain, site_title, timezone, site_language, created_at) VALUES (?, ?, 'Second media site', 'UTC', 'en', UTC_TIMESTAMP())"))
            .bind(alice).bind(format!("second-{alice}.example.test")).execute(&pool).await.unwrap().last_insert_id();
        request(
            &app,
            "GET",
            &format!("/ord-manage/workspaces/{second_site}"),
            vec![],
            &cookies,
            "",
        )
        .await;
        assert_eq!(
            request(&app, "GET", &detail, vec![], &cookies, "").await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/media/upload",
                multipart(&fields, "photo.png", &png),
                &cookies,
                upload_type
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
        let wrong_site = format!("csrf={csrf}&workspace_id={second_site}&alt_text=wrong");
        assert_eq!(
            request(
                &app,
                "POST",
                &detail,
                wrong_site.into_bytes(),
                &cookies,
                form_type
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        let wrong_delete = format!("csrf={csrf}&workspace_id={second_site}&confirm=delete");
        assert_eq!(
            request(
                &app,
                "POST",
                &format!("{detail}/delete"),
                wrong_delete.into_bytes(),
                &cookies,
                form_type
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        sqlx::query(&crate::db::sql(
            "UPDATE media_assets SET byte_size = ? WHERE id = ?",
        ))
        .bind(MAX_ACCOUNT)
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
        let second_site_string = second_site.to_string();
        let second_fields = [
            ("csrf", csrf.as_str()),
            ("workspace_id", second_site_string.as_str()),
        ];
        assert_eq!(
            request(
                &app,
                "POST",
                "/ord-manage/media/upload",
                multipart(&second_fields, "second.png", &png),
                &cookies,
                upload_type
            )
            .await
            .0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        sqlx::query(&crate::db::sql(
            "UPDATE media_assets SET byte_size = ? WHERE id = ?",
        ))
        .bind(png.len() as u64)
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
        request(
            &app,
            "GET",
            &format!("/ord-manage/workspaces/{site}"),
            vec![],
            &cookies,
            "",
        )
        .await;
        let delete_path = format!("{detail}/delete");
        assert_eq!(
            request(&app, "GET", &delete_path, vec![], &cookies, "")
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(
            request(&app, "GET", &url, vec![], "", "").await.0,
            StatusCode::OK
        );
        let missing_confirmation = format!("csrf={csrf}&workspace_id={site}");
        assert_eq!(
            request(
                &app,
                "POST",
                &delete_path,
                missing_confirmation.into_bytes(),
                &cookies,
                form_type
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            request(
                &app,
                "POST",
                &delete_path,
                format!("workspace_id={site}&confirm=delete").into_bytes(),
                &cookies,
                form_type
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        let delete = format!("csrf={csrf}&workspace_id={site}&confirm=delete");
        let (status, headers, _) = request(
            &app,
            "POST",
            &delete_path,
            delete.clone().into_bytes(),
            &cookies,
            form_type,
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers[header::LOCATION], "/ord-manage/media?deleted=1");
        for path in [&url, &thumb, &detail] {
            assert_eq!(
                request(&app, "GET", path, vec![], &cookies, "").await.0,
                StatusCode::NOT_FOUND
            );
        }
        assert_eq!(
            request(
                &app,
                "POST",
                &delete_path,
                delete.into_bytes(),
                &cookies,
                form_type
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            request(&app, "GET", &pdf_url, vec![], "", "").await.0,
            StatusCode::OK
        );
        for user in [alice, bob] {
            sqlx::query(&crate::db::sql("DELETE FROM users WHERE id = ?"))
                .bind(user)
                .execute(&pool)
                .await
                .unwrap();
        }
    }
}
