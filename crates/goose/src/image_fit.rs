use std::io::Cursor;

use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageFormat, RgbImage};
use rmcp::model::{ContentBlock, ImageContent, ResourceContents, TextContent};

use crate::conversation::message::{Message, MessageContent};

/// Maximum size, in bytes, of an image payload after base64 encoding.
pub(crate) const MAX_ENCODED_IMAGE_BYTES: usize = 512 * 1024;

/// Longest side, in pixels, that an oversized image is scaled down to first.
const MAX_DIMENSION: u32 = 1568;

/// Smallest longest side an oversized image is scaled down to before giving up.
const MIN_DIMENSION: u32 = 32;

const JPEG_QUALITY: u8 = 85;

pub(crate) struct FittedImage {
    pub data: String,
    pub mime_type: String,
    pub bytes: usize,
    pub width: u32,
    pub height: u32,
}

/// Whether a base64 payload is already within the encoded image limit.
pub(crate) fn encoded_within_cap(data: &str) -> bool {
    data.len() <= MAX_ENCODED_IMAGE_BYTES
}

fn encode_png(image: &DynamicImage) -> Result<Vec<u8>, String> {
    let mut buffer = Cursor::new(Vec::new());
    image
        .write_to(&mut buffer, ImageFormat::Png)
        .map_err(|error| format!("failed to encode PNG: {error}"))?;
    Ok(buffer.into_inner())
}

fn flatten_to_white(image: &DynamicImage) -> RgbImage {
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    let mut rgb = RgbImage::new(width, height);
    for (x, y, pixel) in rgba.enumerate_pixels() {
        let alpha = pixel[3] as u32;
        let blend = |channel: u8| ((channel as u32 * alpha + 255 * (255 - alpha)) / 255) as u8;
        rgb.put_pixel(
            x,
            y,
            image::Rgb([blend(pixel[0]), blend(pixel[1]), blend(pixel[2])]),
        );
    }
    rgb
}

fn encode_jpeg(image: &DynamicImage) -> Result<Vec<u8>, String> {
    let rgb = flatten_to_white(image);
    let mut buffer = Vec::new();
    JpegEncoder::new_with_quality(&mut buffer, JPEG_QUALITY)
        .encode_image(&rgb)
        .map_err(|error| format!("failed to encode JPEG: {error}"))?;
    Ok(buffer)
}

fn scaled_dimensions(width: u32, height: u32, long_side: u32) -> (u32, u32) {
    let current = width.max(height);
    if current <= long_side {
        return (width, height);
    }
    let scale = long_side as f64 / current as f64;
    (
        ((width as f64 * scale).round() as u32).max(1),
        ((height as f64 * scale).round() as u32).max(1),
    )
}

/// Downscale and recompress `image` until its base64 payload fits
/// [`MAX_ENCODED_IMAGE_BYTES`], keeping the aspect ratio. Lossless PNG is tried
/// first for non-JPEG sources, then JPEG with transparency flattened onto white.
pub(crate) fn fit_image(image: &DynamicImage, prefer_jpeg: bool) -> Result<FittedImage, String> {
    let (original_width, original_height) = image.dimensions();
    if original_width == 0 || original_height == 0 {
        return Err("image has no pixels".to_string());
    }

    let mut long_side = original_width.max(original_height).min(MAX_DIMENSION);
    let mut use_jpeg = prefer_jpeg;

    for _ in 0..16 {
        let (width, height) = scaled_dimensions(original_width, original_height, long_side);
        let resized;
        let candidate = if (width, height) == (original_width, original_height) {
            image
        } else {
            resized = image.resize(width, height, FilterType::Lanczos3);
            &resized
        };
        let (bytes, mime_type) = if use_jpeg {
            (encode_jpeg(candidate)?, "image/jpeg")
        } else {
            (encode_png(candidate)?, "image/png")
        };
        let data = base64::prelude::BASE64_STANDARD.encode(&bytes);
        if encoded_within_cap(&data) {
            return Ok(FittedImage {
                data,
                mime_type: mime_type.to_string(),
                bytes: bytes.len(),
                width,
                height,
            });
        }
        if !use_jpeg {
            use_jpeg = true;
            continue;
        }
        if long_side <= MIN_DIMENSION {
            break;
        }
        let ratio = (MAX_ENCODED_IMAGE_BYTES as f64 / data.len() as f64).sqrt() * 0.9;
        long_side = ((long_side as f64 * ratio) as u32)
            .max(MIN_DIMENSION)
            .min(long_side - 1);
    }

    Err(format!(
        "image could not be fitted within {MAX_ENCODED_IMAGE_BYTES} encoded bytes"
    ))
}

fn fit_encoded_image(data: &str) -> Result<FittedImage, String> {
    let bytes = base64::prelude::BASE64_STANDARD
        .decode(data)
        .map_err(|error| format!("invalid base64: {error}"))?;
    let format = image::guess_format(&bytes).map_err(|_| "unsupported image format".to_string())?;
    let decoded = image::load_from_memory_with_format(&bytes, format)
        .map_err(|error| format!("decode failed: {error}"))?;
    fit_image(&decoded, format == ImageFormat::Jpeg)
}

fn omitted_image_text(mime_type: &str, encoded_len: usize, reason: &str) -> String {
    format!(
        "[Image omitted: {mime_type} image was {encoded_len} bytes after base64 encoding, over the {MAX_ENCODED_IMAGE_BYTES} byte limit, and could not be converted ({reason}).]"
    )
}

enum ImageFitOutcome {
    Unchanged,
    Replaced(ImageContent),
    Omitted(String),
}

fn fit_image_content(image: &ImageContent) -> ImageFitOutcome {
    if encoded_within_cap(&image.data) {
        return ImageFitOutcome::Unchanged;
    }
    match fit_encoded_image(&image.data) {
        Ok(fitted) => {
            let mut resized = image.clone();
            resized.data = fitted.data;
            resized.mime_type = fitted.mime_type;
            ImageFitOutcome::Replaced(resized)
        }
        Err(reason) => ImageFitOutcome::Omitted(omitted_image_text(
            &image.mime_type,
            image.data.len(),
            &reason,
        )),
    }
}

fn fit_content_block(block: ContentBlock) -> ContentBlock {
    match block {
        ContentBlock::Image(image) => match fit_image_content(&image) {
            ImageFitOutcome::Unchanged => ContentBlock::Image(image),
            ImageFitOutcome::Replaced(resized) => ContentBlock::Image(resized),
            ImageFitOutcome::Omitted(text) => ContentBlock::text(text),
        },
        ContentBlock::Resource(mut embedded) => {
            let mut omitted = None;
            if let ResourceContents::BlobResourceContents {
                mime_type, blob, ..
            } = &mut embedded.resource
            {
                let mime = mime_type.clone().unwrap_or_default();
                if mime.starts_with("image/") && !encoded_within_cap(blob) {
                    match fit_encoded_image(blob.as_str()) {
                        Ok(fitted) => {
                            *blob = fitted.data;
                            *mime_type = Some(fitted.mime_type);
                        }
                        Err(reason) => {
                            omitted = Some(omitted_image_text(&mime, blob.len(), &reason));
                        }
                    }
                }
            }
            match omitted {
                Some(text) => ContentBlock::text(text),
                None => ContentBlock::Resource(embedded),
            }
        }
        other => other,
    }
}

fn message_has_oversized_image(message: &Message) -> bool {
    message.content.iter().any(|content| match content {
        MessageContent::Image(image) => !encoded_within_cap(&image.data),
        MessageContent::ToolResponse(response) => {
            response.tool_result.as_ref().is_ok_and(|result| {
                result.content.iter().any(|block| match block {
                    ContentBlock::Image(image) => !encoded_within_cap(&image.data),
                    ContentBlock::Resource(embedded) => match &embedded.resource {
                        ResourceContents::BlobResourceContents {
                            mime_type, blob, ..
                        } => {
                            mime_type
                                .as_deref()
                                .is_some_and(|mime| mime.starts_with("image/"))
                                && !encoded_within_cap(blob)
                        }
                        _ => false,
                    },
                    _ => false,
                })
            })
        }
        _ => false,
    })
}

fn fit_message_images(message: &Message) -> Message {
    if !message_has_oversized_image(message) {
        return message.clone();
    }
    let mut fitted = message.clone();
    let content = std::mem::take(&mut fitted.content);
    fitted.content = content
        .into_iter()
        .map(|block| match block {
            MessageContent::Image(image) => match fit_image_content(&image) {
                ImageFitOutcome::Unchanged => MessageContent::Image(image),
                ImageFitOutcome::Replaced(resized) => MessageContent::Image(resized),
                ImageFitOutcome::Omitted(text) => MessageContent::Text(TextContent::new(text)),
            },
            MessageContent::ToolResponse(mut response) => {
                if let Ok(result) = &mut response.tool_result {
                    for block in &mut result.content {
                        let current = std::mem::replace(block, ContentBlock::text(""));
                        *block = fit_content_block(current);
                    }
                }
                MessageContent::ToolResponse(response)
            }
            other => other,
        })
        .collect();
    fitted
}

/// Fit every image in `messages` under the encoded limit before they are sent
/// to a provider. Oversized images are downscaled when they can be decoded and
/// replaced by a short text note when they cannot. The saved conversation is
/// not modified.
pub(crate) fn fit_history_images(messages: &[Message]) -> Vec<Message> {
    messages.iter().map(fit_message_images).collect()
}

#[cfg(test)]
pub(crate) fn noisy_image(width: u32, height: u32) -> DynamicImage {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let image = RgbImage::from_fn(width, height, |_, _| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let bytes = state.to_le_bytes();
        image::Rgb([bytes[0], bytes[1], bytes[2]])
    });
    DynamicImage::ImageRgb8(image)
}

#[cfg(test)]
pub(crate) fn png_base64(image: &DynamicImage) -> String {
    base64::prelude::BASE64_STANDARD.encode(encode_png(image).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::CallToolResult;

    fn oversized_png(width: u32, height: u32) -> String {
        let data = png_base64(&noisy_image(width, height));
        assert!(
            data.len() > MAX_ENCODED_IMAGE_BYTES,
            "test image should exceed the cap, got {} bytes",
            data.len()
        );
        data
    }

    #[test]
    fn encoded_within_cap_checks_base64_length() {
        assert!(encoded_within_cap(&"A".repeat(MAX_ENCODED_IMAGE_BYTES)));
        assert!(!encoded_within_cap(
            &"A".repeat(MAX_ENCODED_IMAGE_BYTES + 1)
        ));
    }

    #[test]
    fn fit_image_downscales_oversized_image_under_the_cap() {
        let image = noisy_image(1200, 900);
        let fitted = fit_image(&image, false).unwrap();

        assert!(encoded_within_cap(&fitted.data));
        assert!(fitted.width <= MAX_DIMENSION && fitted.height <= MAX_DIMENSION);
        assert!(fitted.width < 1200 && fitted.height < 900);
        assert!(fitted.mime_type == "image/png" || fitted.mime_type == "image/jpeg");
        let decoded = base64::prelude::BASE64_STANDARD
            .decode(&fitted.data)
            .unwrap();
        assert_eq!(decoded.len(), fitted.bytes);
        let preview = image::load_from_memory(&decoded).unwrap();
        assert_eq!(
            (preview.width(), preview.height()),
            (fitted.width, fitted.height)
        );
        assert!((fitted.width as f64 / fitted.height as f64 - 1200.0 / 900.0).abs() < 0.01);
    }

    #[test]
    fn fit_encoded_image_rejects_invalid_or_non_image_data() {
        assert!(fit_encoded_image("not base64!").is_err());
        let not_an_image =
            base64::prelude::BASE64_STANDARD.encode(vec![0u8; MAX_ENCODED_IMAGE_BYTES]);
        assert!(fit_encoded_image(&not_an_image).is_err());
    }

    #[test]
    fn fit_history_images_shrinks_oversized_user_and_tool_images() {
        let big = oversized_png(1200, 900);
        let messages = vec![
            Message::user()
                .with_text("look")
                .with_image(big.clone(), "image/png"),
            Message::assistant().with_tool_request(
                "tool-1",
                Ok(rmcp::model::CallToolRequestParams::new("read_image")),
            ),
            Message::user().with_tool_response(
                "tool-1",
                Ok(CallToolResult::success(vec![
                    ContentBlock::text("Loaded image"),
                    ContentBlock::image(big.clone(), "image/png"),
                ])),
            ),
        ];

        let fitted = fit_history_images(&messages);

        let user_image = fitted[0]
            .content
            .iter()
            .find_map(|content| match content {
                MessageContent::Image(image) => Some(image),
                _ => None,
            })
            .expect("user image should remain an image");
        assert!(encoded_within_cap(&user_image.data));

        let tool_image = fitted[2]
            .content
            .iter()
            .find_map(|content| match content {
                MessageContent::ToolResponse(response) => response
                    .tool_result
                    .as_ref()
                    .ok()?
                    .content
                    .iter()
                    .find_map(|block| match block {
                        ContentBlock::Image(image) => Some(image.clone()),
                        _ => None,
                    }),
                _ => None,
            })
            .expect("tool image should remain an image");
        assert!(encoded_within_cap(&tool_image.data));

        let original = match &messages[0].content[1] {
            MessageContent::Image(image) => image,
            other => panic!("expected image, got {other:?}"),
        };
        assert_eq!(original.data, big, "saved conversation must be untouched");
    }

    #[test]
    fn fit_history_images_replaces_unconvertible_oversized_image_with_text() {
        let garbage = "!".repeat(MAX_ENCODED_IMAGE_BYTES + 1);
        let messages = vec![Message::user()
            .with_text("look")
            .with_image(garbage, "image/png")];

        let fitted = fit_history_images(&messages);

        let text = fitted[0]
            .content
            .iter()
            .filter_map(|content| match content {
                MessageContent::Text(text) => Some(text.text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Image omitted"), "{text}");
        assert!(fitted[0]
            .content
            .iter()
            .all(|content| !matches!(content, MessageContent::Image(_))));
    }

    #[test]
    fn fit_history_images_leaves_under_cap_images_untouched() {
        let messages = vec![Message::user()
            .with_text("small")
            .with_image("dXNlcg==", "image/png")];

        let fitted = fit_history_images(&messages);

        match &fitted[0].content[1] {
            MessageContent::Image(image) => {
                assert_eq!(image.data, "dXNlcg==");
                assert_eq!(image.mime_type, "image/png");
            }
            other => panic!("expected image, got {other:?}"),
        }
    }
}
