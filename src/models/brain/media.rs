use std::sync::{Arc, Mutex, OnceLock};

use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    DynamicImage, ExtendedColorType, RgbaImage, codecs::jpeg::JpegEncoder, imageops::FilterType,
};
use serde_json::{Value, json};
use xxhash_rust::xxh3::xxh3_64;

use crate::{control::ResultMsg, models::ModelError};

/// Last encoded frame: (content hash, limit, base64 JPEG). The observe
/// loop frequently re-sends an unchanged screen (waiting on an app, a
/// verify step); hashing the raw frame is far cheaper than resize +
/// RGB conversion + JPEG encode + base64, so an identical frame at the
/// same limit reuses the previous encoding byte for byte.
fn last_frame() -> &'static Mutex<Option<(u64, u32, String)>> {
    static LAST: OnceLock<Mutex<Option<(u64, u32, String)>>> = OnceLock::new();
    LAST.get_or_init(|| Mutex::new(None))
}

fn frame_hash(frame: &RgbaImage) -> u64 {
    // Dimensions are part of the identity: identical bytes at a different
    // geometry are a different image.
    let mut seed = u64::from(frame.width()) << 32 | u64::from(frame.height());
    seed ^= xxh3_64(frame.as_raw());
    seed
}

/// Encode off the async executor, preserving aspect ratio without upscaling.
pub async fn jpeg(frame: Arc<RgbaImage>, limit: u32) -> Result<String, ModelError> {
    tokio::task::spawn_blocking(move || {
        if frame.width() == 0 || frame.height() == 0 {
            return Err(ModelError::Protocol("Empty screen capture".into()));
        }
        let hash = frame_hash(&frame);
        // Scope the guard: it must be released before encoding, or the
        // store at the end would deadlock on the same mutex.
        let cached = {
            let cache = last_frame().lock().unwrap();
            match &*cache {
                Some((cached_hash, cached_limit, encoded))
                    if *cached_hash == hash && *cached_limit == limit =>
                {
                    Some(encoded.clone())
                }
                _ => None,
            }
        };
        if let Some(encoded) = cached {
            return Ok(encoded);
        }
        // Single resize, straight to the model limit. (The driver only
        // resizes when the caller set an explicit max_size.)
        let image = DynamicImage::ImageRgba8(Arc::unwrap_or_clone(frame));
        let image = if image.width().max(image.height()) > limit {
            image.resize(limit, limit, FilterType::Triangle)
        } else {
            image
        };
        let rgb = image.into_rgb8();
        // Pre-size the output: a q80 screenshot JPEG is roughly a tenth
        // to a quarter of the raw RGB bytes; avoid repeated regrowth.
        let mut bytes = Vec::with_capacity((rgb.as_raw().len() / 6).max(8192));
        JpegEncoder::new_with_quality(&mut bytes, 80)
            .encode(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                ExtendedColorType::Rgb8,
            )
            .map_err(|_| ModelError::Protocol("Cannot encode screen capture".into()))?;
        let encoded = STANDARD.encode(bytes);
        *last_frame().lock().unwrap() = Some((hash, limit, encoded.clone()));
        Ok(encoded)
    })
    .await
    .map_err(|_| ModelError::Unavailable("Image encoder".into()))?
}

pub fn tool_result(result: ResultMsg) -> Value {
    match result {
        ResultMsg::Executed { receipt, timings } => json!({
            "status":"executed", "observation_id":receipt.observation_id,
            "queued_ms":timings.queued.as_millis(), "grounding_ms":timings.grounding.map(|t| t.as_millis()),
            "execution_ms":timings.execution.as_millis()
        }),
        ResultMsg::Verified(evidence) => json!({
            "status":"verified", "observation_id":evidence.observation_id,
            "verdict":evidence.verdict, "elapsed_ms":evidence.elapsed.as_millis()
        }),
        ResultMsg::Failed(reason) => json!({"status":"failed", "reason":reason}),
        ResultMsg::Nack {
            reason,
            current_generation,
            current_revision,
        } => json!({
            "status":"nack", "reason":reason, "current_generation":current_generation,
            "current_revision":current_revision
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_distinguishes_geometry_and_content() {
        let a = RgbaImage::from_pixel(4, 2, image::Rgba([10, 20, 30, 255]));
        let b = RgbaImage::from_pixel(2, 4, image::Rgba([10, 20, 30, 255]));
        let c = RgbaImage::from_pixel(4, 2, image::Rgba([10, 20, 31, 255]));
        assert_ne!(frame_hash(&a), frame_hash(&b));
        assert_ne!(frame_hash(&a), frame_hash(&c));
        assert_eq!(frame_hash(&a), frame_hash(&a.clone()));
    }

    #[tokio::test]
    async fn unchanged_frame_reuses_encoding() {
        let frame = Arc::new(RgbaImage::from_pixel(
            64,
            64,
            image::Rgba([200, 30, 30, 255]),
        ));
        let first = jpeg(frame.clone(), 1024).await.unwrap();
        let second = jpeg(frame, 1024).await.unwrap();
        assert_eq!(first, second);
        assert!(!first.is_empty());
    }
}
