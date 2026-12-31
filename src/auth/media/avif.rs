use super::*;
use image::{
    DynamicImage,
    codecs::{png::PngDecoder, webp::WebPDecoder},
};
use sha2::{Digest, Sha256};

pub(super) fn supported(mime: &str) -> bool {
    matches!(mime, "image/jpeg" | "image/png" | "image/webp")
}

pub(super) fn is_static(
    bytes: &[u8],
    format: ImageFormat,
    limits: &Limits,
) -> Result<bool, &'static str> {
    let source = Cursor::new(bytes);
    match format {
        ImageFormat::Jpeg => Ok(true),
        ImageFormat::Png => PngDecoder::with_limits(source, limits.clone())
            .and_then(|decoder| decoder.is_apng())
            .map(|animated| !animated)
            .map_err(|_| "Could not check PNG animation."),
        ImageFormat::WebP => WebPDecoder::new(source)
            .map(|decoder| !decoder.has_animation())
            .map_err(|_| "Could not check WebP animation."),
        _ => Ok(false),
    }
}

pub(super) fn encode(image: &DynamicImage) -> Result<Vec<u8>, &'static str> {
    let pixels: Vec<_> = image::GenericImageView::pixels(image)
        .map(|(_, _, image::Rgba([r, g, b, a]))| ravif::RGBA8::new(r, g, b, a))
        .collect();
    let data = ravif::Encoder::new()
        .with_quality(70.)
        .with_speed(9)
        .with_bit_depth(ravif::BitDepth::Eight)
        .with_num_threads(Some(1))
        .encode_rgba(ravif::Img::new(
            pixels.as_slice(),
            image.width() as usize,
            image.height() as usize,
        ))
        .map_err(|_| "Could not encode the image as AVIF.")?
        .avif_file;
    if data.len() > MAX_FILE {
        return Err("The converted AVIF would exceed 10 MB.");
    }
    Ok(data)
}

// One file per request so a selection can report progress and partial failures.
pub(super) async fn convert(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Form(values): Form<Values>,
) -> PageResult {
    let ctx = context(&state, &headers).await?;
    verify(&state, &headers, &ctx, &values)?;
    let asset = load(&state, &ctx, id).await?;
    let skipped = || Json(serde_json::json!({"converted":false})).into_response();
    if !supported(&asset.mime) {
        return Ok(skipped());
    }
    let bytes: Vec<u8> = database(
        sqlx::query_scalar(&crate::db::sql(
            "SELECT data FROM media_assets WHERE id = ? AND workspace_id = ? AND mime_type = ?",
        ))
        .bind(id)
        .bind(ctx.workspace_id)
        .bind(&asset.mime)
        .fetch_optional(&state.pool)
        .await,
    )?
    .ok_or_else(|| {
        failure(
            StatusCode::CONFLICT,
            "The image changed. Refresh and try again.",
        )
    })?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let prepared = process_upload(asset.filename, bytes, Processing::Avif, false).await?;
    if prepared.mime != "image/avif" {
        return Ok(skipped());
    }
    save_replacement(&state, &ctx, id, prepared, Some(digest)).await?;
    Ok(Json(serde_json::json!({"converted":true})).into_response())
}
