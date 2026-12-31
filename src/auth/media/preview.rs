use super::*;
use image::DynamicImage;
use sha2::{Digest, Sha256};

// Only these sizes are cacheable. The library uses its stored 360 x 240 PNG
// as input so opening the grid never decodes a page of full-size originals.
const WIDTHS: [u32; 4] = [160, 384, 640, 1152];
const LIBRARY: u32 = 360;

pub(super) async fn initialize(pool: &MySqlPool) -> Result<(), sqlx::Error> {
    sqlx::query(&crate::db::sql(
        "CREATE TABLE IF NOT EXISTS media_previews (
            media_id BIGINT UNSIGNED NOT NULL,
            width SMALLINT UNSIGNED NOT NULL,
            data MEDIUMBLOB NULL,
            PRIMARY KEY (media_id, width),
            FOREIGN KEY (media_id) REFERENCES media_assets(id) ON DELETE CASCADE
        ) ENGINE=InnoDB",
    ))
    .execute(pool)
    .await?;
    Ok(())
}

pub(super) async fn thumbnail(
    State(state): State<AppState>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> PageResult {
    serve(&state.pool, &key, LIBRARY, &headers).await
}

pub(super) async fn resized(
    State(state): State<AppState>,
    Path((key, width)): Path<(String, u32)>,
    headers: HeaderMap,
) -> PageResult {
    if !WIDTHS.contains(&width) {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    serve(&state.pool, &key, width, &headers).await
}

async fn serve(pool: &MySqlPool, key: &str, width: u32, headers: &HeaderMap) -> PageResult {
    if !valid_key(key) {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    let source = if width == LIBRARY {
        "m.thumbnail"
    } else {
        "m.data"
    };
    // A NULL cache value means the input was already smaller. Don't store it twice.
    let cached = crate::db::sql(&format!(
        "SELECT COALESCE(p.data, {source}) FROM media_assets m
         JOIN media_previews p ON p.media_id = m.id AND p.width = ? WHERE m.public_key = ?"
    ));
    if let Some(bytes) = database(
        sqlx::query_scalar::<_, Vec<u8>>(&cached)
            .bind(width)
            .bind(key)
            .fetch_optional(pool)
            .await,
    )? {
        return Ok(thumbnail_response(bytes, headers));
    }
    let permit = IMAGE_JOBS
        .acquire()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    let row = database(
        sqlx::query(&crate::db::sql(&format!(
            "SELECT m.id, {source} AS source_bytes FROM media_assets m WHERE m.public_key = ?
         AND m.mime_type LIKE 'image/%' AND m.thumbnail IS NOT NULL"
        )))
        .bind(key)
        .fetch_optional(pool)
        .await,
    )?
    .ok_or_else(|| StatusCode::NOT_FOUND.into_response())?;
    let id = row.get::<u64, _>("id");
    let bytes = row.get::<Vec<u8>, _>("source_bytes");
    drop(row);
    let (digest, bytes, original) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let digest = format!("{:x}", Sha256::digest(&bytes));
        match encode(&bytes, width) {
            Some(smaller) => (digest, smaller, false),
            None => (digest, bytes, true),
        }
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    // Check the source while inserting. A simultaneous replacement can keep
    // both the key and the timestamp, but must never receive the old preview.
    let insert = crate::db::sql(&format!(
        "INSERT IGNORE INTO media_previews (media_id, width, data)
         SELECT m.id, ?, ? FROM media_assets m WHERE m.id = ? AND SHA2({source}, 256) = ?"
    ));
    if sqlx::query(&insert)
        .bind(width)
        .bind((!original).then_some(bytes.as_slice()))
        .bind(id)
        .bind(digest)
        .execute(pool)
        .await
        .is_err()
    {
        eprintln!("Could not cache media preview");
    }
    Ok(thumbnail_response(bytes, headers))
}

fn encode(bytes: &[u8], width: u32) -> Option<Vec<u8>> {
    let format = image::guess_format(bytes).ok()?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(192 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    if decoder.total_bytes() > 192 * 1024 * 1024 {
        return None;
    }
    let orientation = decoder.orientation().ok();
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    if let Some(orientation) = orientation {
        image.apply_orientation(orientation);
    }
    encode_resized(&image, width, bytes.len(), format)
}

// Ord encodes AVIF without a native decoder. Generate the responsive variants
// from the oriented source before replacing it, in the same transaction.
pub(super) fn prepare_avif(image: &DynamicImage, len: usize) -> Vec<(u32, Option<Vec<u8>>)> {
    WIDTHS
        .into_iter()
        .map(|width| {
            let smaller = if image.width().max(image.height()) <= width {
                None
            } else {
                encode_resized(image, width, len, ImageFormat::Avif)
            };
            (width, smaller)
        })
        .collect()
}

pub(super) async fn store(
    tx: &mut Transaction<'_, MySql>,
    id: u64,
    previews: Vec<(u32, Option<Vec<u8>>)>,
) -> Result<(), Response> {
    for (width, data) in previews {
        database(
            sqlx::query(&crate::db::sql(
                "INSERT INTO media_previews (media_id, width, data) VALUES (?, ?, ?)",
            ))
            .bind(id)
            .bind(width)
            .bind(data)
            .execute(&mut **tx)
            .await,
        )?;
    }
    Ok(())
}

fn encode_resized(
    image: &DynamicImage,
    width: u32,
    len: usize,
    format: ImageFormat,
) -> Option<Vec<u8>> {
    let height = if width == LIBRARY { 240 } else { width };
    let resized = image.width() > width || image.height() > height;
    let small = resized.then(|| image.thumbnail(width, height));
    let image = small.as_ref().unwrap_or(image);
    let mut output = Cursor::new(Vec::new());
    if image.color().has_alpha() && image.to_rgba8().pixels().any(|pixel| pixel[3] != 255) {
        image.write_to(&mut output, ImageFormat::WebP).ok()?;
    } else {
        let quality = if width >= 1000 {
            81
        } else if width >= 640 {
            77
        } else {
            73
        };
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut output, quality)
            .encode_image(&image.to_rgb8())
            .ok()?;
    }
    let mut encoded = output.into_inner();
    if resized && encoded.len() >= len && format == ImageFormat::Png {
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, ImageFormat::Png).ok()?;
        if png.get_ref().len() < encoded.len() {
            encoded = png.into_inner();
        }
    }
    (encoded.len() < len || resized && len > 512 * 1024).then_some(encoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn photo_previews_reduce_bytes_and_preserve_proportions() {
        let rgb = image::RgbImage::from_fn(1600, 1200, |x, y| {
            let value = x.wrapping_mul(71) ^ y.wrapping_mul(43);
            image::Rgb([(value % 255) as u8, (x % 255) as u8, (y % 255) as u8])
        });
        let mut bytes = Cursor::new(Vec::new());
        rgb.write_to(&mut bytes, ImageFormat::Png).unwrap();
        let data = bytes.into_inner();
        for width in [384, 1152] {
            let result = encode(&data, width).unwrap();
            let decoded = image::load_from_memory(&result).unwrap();
            assert_eq!(decoded.width(), width);
            assert_eq!(decoded.height(), width * 3 / 4);
            assert!(result.len() < data.len());
            assert_eq!(image::guess_format(&result).unwrap(), ImageFormat::Jpeg);
        }
    }

    #[test]
    fn transparent_pixels_survive_resizing() {
        let pixels = image::RgbaImage::from_fn(800, 600, |x, y| {
            image::Rgba([
                x as u8,
                y as u8,
                (x ^ y) as u8,
                if x < 100 { 0 } else { 255 },
            ])
        });
        let mut data = Cursor::new(vec![]);
        pixels.write_to(&mut data, ImageFormat::Png).unwrap();
        let reduced = encode(data.get_ref(), 160).unwrap();
        let result = image::load_from_memory(&reduced).unwrap().to_rgba8();
        assert_eq!(result.dimensions(), (160, 120));
        assert_eq!(result.get_pixel(0, 0)[3], 0);
    }
}
