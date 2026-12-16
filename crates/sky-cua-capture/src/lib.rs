//! Shared model-facing screenshot preparation for the desktop backends.
//!
//! Linux, Windows GDI and macOS ScreenCaptureKit acquire raw captures in
//! platform-specific ways, but the bounded, re-encoded image handed
//! to the model must be identical: downscaled (never upscaled) to fit the model
//! bounds, encoded as WebP by default, and described with honest pixel and
//! encoding metadata so action coordinates can be mapped back to the underlying
//! display. All three backends use the same encoder and metadata mapping.

pub mod regions;

use std::path::{Path, PathBuf};
use std::time::Instant;

use image::ImageEncoder;
use sky_cua_platform::Env;
use sky_cua_platform::config::{
    MODEL_SCREENSHOT_FORMAT_ENV, MODEL_SCREENSHOT_JPEG_QUALITY_ENV,
    MODEL_SCREENSHOT_WEBP_QUALITY_ENV,
};
use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{CaptureInfo, CoordinateSpace, ModelImageFormat, PixelSize};

const MODEL_SCREENSHOT_MAX_WIDTH: u32 = 1440;
const MODEL_SCREENSHOT_MAX_HEIGHT: u32 = 900;
const MODEL_SCREENSHOT_JPEG_QUALITY: u8 = 85;
const MODEL_SCREENSHOT_WEBP_QUALITY: u8 = 85;
/// libwebp's default effort, from 0 (fastest) to 6.
const MODEL_SCREENSHOT_WEBP_METHOD: i32 = 4;
const MODEL_SCREENSHOT_MIN_BOUND: u32 = 64;
const MODEL_SCREENSHOT_MAX_BOUND: u32 = 4096;
const MODEL_SCREENSHOT_MAX_WIDTH_ENV: &str = "SKY_CUA_MODEL_SCREENSHOT_MAX_WIDTH";
const MODEL_SCREENSHOT_MAX_HEIGHT_ENV: &str = "SKY_CUA_MODEL_SCREENSHOT_MAX_HEIGHT";

/// Resampling filter for shrinking oversized captures. Lanczos3 is the sharpest
/// filter the `image` crate provides; it preserves edge and text detail on
/// downscaled UI better than Triangle, CatmullRom, or Gaussian. It is only ever
/// applied to downscale — captures already within the model bounds pass through
/// untouched (see `prepare_model_capture_with_format`).
const MODEL_SCREENSHOT_FILTER: image::imageops::FilterType = image::imageops::FilterType::Lanczos3;

/// Metadata describing a prepared model-facing capture image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCaptureImage {
    /// Path to the bounded, re-encoded model image.
    pub path: PathBuf,
    /// Pixel dimensions of the bounded model image.
    pub pixel_size: Option<PixelSize>,
    /// Path to the raw capture the model image was derived from, when retained.
    pub original_path: Option<PathBuf>,
    /// Pixel dimensions of the raw capture.
    pub original_pixel_size: Option<PixelSize>,
    /// Encoding container the model image was written with.
    pub format: ModelScreenshotFormat,
    /// Encoder quality the model image was written with.
    pub quality: u8,
    /// On-disk size of the model image, when stat succeeds.
    pub bytes: Option<u64>,
    /// Wall-clock encode time in milliseconds.
    pub encode_ms: u64,
}

impl ModelCaptureImage {
    /// Apply the encoded image after the backend has determined the captured
    /// logical rectangle. The raw display scale no longer applies after resize.
    pub fn apply_to(self, capture: &mut CaptureInfo) {
        capture.coordinate_space = Some(CoordinateSpace::StreamPixels);
        capture.pixel_size = self.pixel_size;
        capture.original_pixel_size = self.original_pixel_size;
        capture.screenshot_path = Some(self.path.display().to_string());
        capture.original_screenshot_path =
            self.original_path.map(|path| path.display().to_string());
        capture.model_image_format = Some(match self.format {
            ModelScreenshotFormat::Jpeg => ModelImageFormat::Jpeg,
            ModelScreenshotFormat::Webp => ModelImageFormat::Webp,
        });
        capture.model_image_quality = Some(self.quality);
        capture.model_image_bytes = self.bytes;
        capture.model_image_encode_ms = Some(self.encode_ms);
        update_model_capture_scale(capture);
    }
}

/// Encoding container for the model-facing capture image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelScreenshotFormat {
    Jpeg,
    Webp,
}

impl ModelScreenshotFormat {
    /// File extension for this format.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }

    /// Canonical lowercase name for this format.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            Self::Webp => "webp",
        }
    }
}

/// How a model image is bounded and encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelImageSettings {
    pub format: ModelScreenshotFormat,
    /// Largest width and height delivered.
    pub bounds: (u32, u32),
    pub quality: u8,
}

impl ModelImageSettings {
    /// Read the `SKY_CUA_MODEL_SCREENSHOT_*` settings.
    pub fn from_env(env: &Env) -> Self {
        let format = model_screenshot_format(env);
        Self {
            format,
            bounds: model_screenshot_bounds(env),
            quality: model_screenshot_quality(env, format),
        }
    }
}

/// Resolve the on-disk path for a model image of the given format under
/// `captures_dir`.
pub fn model_capture_output_path_for_format(
    captures_dir: &Path,
    snapshot_id: &str,
    format: ModelScreenshotFormat,
) -> PathBuf {
    captures_dir.join(format!("{snapshot_id}.{}", format.extension()))
}

/// Prepare a model image from a raw capture file using the configured settings.
pub fn prepare_model_capture(
    captures_dir: &Path,
    snapshot_id: &str,
    source_path: &Path,
) -> Result<ModelCaptureImage, BackendError> {
    prepare_model_capture_with_settings(
        captures_dir,
        snapshot_id,
        source_path,
        ModelImageSettings::from_env(&Env::process()),
    )
}

/// Prepare an already-decoded capture. Pass a raw path only when the backend
/// actually retained the source image.
pub fn prepare_model_capture_from_image(
    captures_dir: &Path,
    snapshot_id: &str,
    image: image::DynamicImage,
    source_path: Option<&Path>,
    original_pixel_size: Option<PixelSize>,
) -> Result<ModelCaptureImage, BackendError> {
    prepare_model_capture_from_image_with_settings(
        captures_dir,
        snapshot_id,
        image,
        source_path,
        original_pixel_size,
        ModelImageSettings::from_env(&Env::process()),
    )
}

/// [`prepare_model_capture_from_image`] with explicit settings.
pub fn prepare_model_capture_from_image_with_settings(
    captures_dir: &Path,
    snapshot_id: &str,
    image: image::DynamicImage,
    source_path: Option<&Path>,
    original_pixel_size: Option<PixelSize>,
    settings: ModelImageSettings,
) -> Result<ModelCaptureImage, BackendError> {
    let mut model = encode_model_capture(captures_dir, snapshot_id, image, settings)?;
    model.original_path = source_path.map(Path::to_path_buf);
    model.original_pixel_size = original_pixel_size.or(model.original_pixel_size);
    Ok(model)
}

/// Prepare a raw file with explicit format, bounds and optional quality.
pub fn prepare_model_capture_with_format(
    captures_dir: &Path,
    snapshot_id: &str,
    source_path: &Path,
    format: ModelScreenshotFormat,
    bounds: (u32, u32),
    quality_override: Option<u8>,
) -> Result<ModelCaptureImage, BackendError> {
    let quality =
        quality_override.unwrap_or_else(|| model_screenshot_quality(&Env::process(), format));
    prepare_model_capture_with_settings(
        captures_dir,
        snapshot_id,
        source_path,
        ModelImageSettings {
            format,
            bounds,
            quality,
        },
    )
}

fn prepare_model_capture_with_settings(
    captures_dir: &Path,
    snapshot_id: &str,
    source_path: &Path,
    settings: ModelImageSettings,
) -> Result<ModelCaptureImage, BackendError> {
    let image = image::ImageReader::open(source_path)
        .map_err(|error| {
            BackendError::new(
                BackendErrorCode::Internal,
                format!(
                    "failed to open raw capture {} for model image preparation: {error}",
                    source_path.display()
                ),
            )
        })?
        .decode()
        .map_err(|error| {
            BackendError::new(
                BackendErrorCode::Internal,
                format!(
                    "failed to decode raw capture {} for model image preparation: {error}",
                    source_path.display()
                ),
            )
        })?;
    let mut model = encode_model_capture(captures_dir, snapshot_id, image, settings)?;
    model.original_path = Some(source_path.to_owned());
    Ok(model)
}

fn encode_model_capture(
    captures_dir: &Path,
    snapshot_id: &str,
    image: image::DynamicImage,
    settings: ModelImageSettings,
) -> Result<ModelCaptureImage, BackendError> {
    let ModelImageSettings {
        format,
        bounds,
        quality,
    } = settings;
    let target_path = model_capture_output_path_for_format(captures_dir, snapshot_id, format);
    if let Some(parent) = target_path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            BackendError::new(
                BackendErrorCode::Internal,
                format!(
                    "failed to create model capture directory {}: {error}",
                    parent.display()
                ),
            )
        })?;
    }

    let original_pixel_size = Some(PixelSize {
        width: image.width(),
        height: image.height(),
    });

    // Only ever downscale. A capture that already fits within the model bounds is
    // handed through untouched: upscaling would invent detail and inflate the
    // payload for no fidelity gain, and resampling at 1:1 would just soften it.
    let resized = if image.width() <= bounds.0 && image.height() <= bounds.1 {
        image
    } else {
        image.resize(bounds.0, bounds.1, MODEL_SCREENSHOT_FILTER)
    };
    let rgb = resized.to_rgb8();
    let encode_started = Instant::now();
    let encoded = encode_rgb(&rgb, format, quality, MODEL_SCREENSHOT_WEBP_METHOD)?;
    std::fs::write(&target_path, &encoded).map_err(|error| {
        BackendError::new(
            BackendErrorCode::Internal,
            format!(
                "failed to write model screenshot {}: {error}",
                target_path.display()
            ),
        )
    })?;
    let encode_ms = encode_started
        .elapsed()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX);
    Ok(ModelCaptureImage {
        pixel_size: Some(PixelSize {
            width: rgb.width(),
            height: rgb.height(),
        }),
        path: target_path,
        original_path: None,
        original_pixel_size,
        format,
        quality,
        bytes: Some(encoded.len() as u64),
        encode_ms,
    })
}

/// Encode without touching the filesystem. Saved model images and in-memory
/// regions share this so a host can decode either the same way.
fn encode_rgb(
    rgb: &image::RgbImage,
    format: ModelScreenshotFormat,
    quality: u8,
    webp_method: i32,
) -> Result<Vec<u8>, BackendError> {
    let failed = |error: &dyn std::fmt::Debug| {
        BackendError::new(
            BackendErrorCode::Internal,
            format!(
                "failed to encode model {} screenshot: {error:?}",
                format.as_str()
            ),
        )
    };
    match format {
        ModelScreenshotFormat::Jpeg => {
            let mut encoded = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, quality)
                .write_image(
                    rgb.as_raw(),
                    rgb.width(),
                    rgb.height(),
                    image::ExtendedColorType::Rgb8,
                )
                .map_err(|error| failed(&error))?;
            Ok(encoded)
        }
        ModelScreenshotFormat::Webp => {
            let mut config =
                webp::WebPConfig::new().map_err(|()| failed(&"unsupported libwebp version"))?;
            config.quality = f32::from(quality);
            config.method = webp_method;
            webp::Encoder::from_rgb(rgb.as_raw(), rgb.width(), rgb.height())
                .encode_advanced(&config)
                .map(|encoded| encoded.to_vec())
                .map_err(|error| failed(&error))
        }
    }
}

/// Derive `logical_to_pixel_scale` from the model image and logical rect on a
/// capture, so action coordinates expressed in model-image pixels map back to the
/// underlying display.
pub fn update_model_capture_scale(capture_info: &mut CaptureInfo) {
    capture_info.logical_to_pixel_scale = None;
    if let (Some(pixel_size), Some(logical_rect)) = (
        capture_info.pixel_size.as_ref(),
        capture_info.logical_rect.as_ref(),
    ) && logical_rect.width > 0.0
    {
        capture_info.logical_to_pixel_scale =
            Some(f64::from(pixel_size.width) / logical_rect.width);
    }
}

fn model_screenshot_bounds(env: &Env) -> (u32, u32) {
    (
        model_screenshot_bound_from_env(
            env,
            MODEL_SCREENSHOT_MAX_WIDTH_ENV,
            MODEL_SCREENSHOT_MAX_WIDTH,
        ),
        model_screenshot_bound_from_env(
            env,
            MODEL_SCREENSHOT_MAX_HEIGHT_ENV,
            MODEL_SCREENSHOT_MAX_HEIGHT,
        ),
    )
}

fn model_screenshot_bound_from_env(env: &Env, name: &str, default: u32) -> u32 {
    model_screenshot_bound_from_value(env.var(name).ok().as_deref(), default)
}

fn model_screenshot_bound_from_value(value: Option<&str>, default: u32) -> u32 {
    value
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|value| (MODEL_SCREENSHOT_MIN_BOUND..=MODEL_SCREENSHOT_MAX_BOUND).contains(value))
        .unwrap_or(default)
}

fn model_screenshot_format(env: &Env) -> ModelScreenshotFormat {
    model_screenshot_format_from_value(env.var(MODEL_SCREENSHOT_FORMAT_ENV).ok().as_deref())
}

fn model_screenshot_format_from_value(value: Option<&str>) -> ModelScreenshotFormat {
    match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("jpg" | "jpeg") => ModelScreenshotFormat::Jpeg,
        // WebP is the default: at equal quality it is meaningfully smaller than
        // JPEG, which trims payload and upload latency. Unknown values also fall
        // back to WebP rather than failing the capture.
        Some("webp") | None => ModelScreenshotFormat::Webp,
        Some(_) => ModelScreenshotFormat::Webp,
    }
}

fn model_screenshot_quality(env: &Env, format: ModelScreenshotFormat) -> u8 {
    let (name, default) = match format {
        ModelScreenshotFormat::Jpeg => (
            MODEL_SCREENSHOT_JPEG_QUALITY_ENV,
            MODEL_SCREENSHOT_JPEG_QUALITY,
        ),
        ModelScreenshotFormat::Webp => (
            MODEL_SCREENSHOT_WEBP_QUALITY_ENV,
            MODEL_SCREENSHOT_WEBP_QUALITY,
        ),
    };
    model_screenshot_quality_from_value(env.var(name).ok().as_deref(), default)
}

fn model_screenshot_quality_from_value(value: Option<&str>, default: u8) -> u8 {
    value
        .and_then(|value| value.parse::<u8>().ok())
        .filter(|value| (1..=100).contains(value))
        .unwrap_or(default)
}

/// Read the pixel dimensions of an image file without fully decoding it.
pub fn pixel_size_from_path(path: &Path) -> Option<PixelSize> {
    let (width, height) = image::image_dimensions(path).ok()?;
    Some(PixelSize { width, height })
}

#[cfg(test)]
mod tests {
    use super::{
        ModelScreenshotFormat, model_screenshot_bound_from_value,
        model_screenshot_format_from_value, model_screenshot_quality_from_value,
        prepare_model_capture, prepare_model_capture_from_image, prepare_model_capture_with_format,
    };

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sky-cua-model-capture-{tag}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir should be created");
        dir
    }

    #[test]
    fn model_capture_parity_with_and_without_a_raw_file() {
        let dir = temp_dir("parity");
        let raw = dir.join("source.png");
        let pixels = image::RgbImage::from_fn(1600, 100, |x, y| {
            image::Rgb([x as u8, y as u8, (x ^ y) as u8])
        });
        pixels.save(&raw).unwrap();
        let from_file = prepare_model_capture(&dir, "file", &raw).unwrap();
        let expected = image::open(&from_file.path).unwrap().to_rgb8();
        // Saved images keep the default libwebp settings, byte for byte.
        let resized = image::DynamicImage::from(pixels.clone())
            .resize(1440, 900, super::MODEL_SCREENSHOT_FILTER)
            .to_rgb8();
        assert_eq!(
            std::fs::read(&from_file.path).unwrap(),
            webp::Encoder::from_rgb(resized.as_raw(), 1440, 90)
                .encode(85.0)
                .to_vec()
        );
        assert_eq!(expected.dimensions(), (1440, 90));
        for path in [Some(raw.as_path()), None] {
            let model =
                prepare_model_capture_from_image(&dir, "memory", pixels.clone().into(), path, None)
                    .unwrap();
            assert_eq!(image::open(&model.path).unwrap().to_rgb8(), expected);
            assert_eq!(model.pixel_size, from_file.pixel_size);
            assert_eq!(model.original_pixel_size, from_file.original_pixel_size);
            assert_eq!(model.original_path.as_deref(), path);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn prepares_model_capture_defaults_to_bounded_webp() {
        let dir = temp_dir("default");
        let source_path = dir.join("source.png");
        let image = image::RgbImage::from_pixel(2560, 1440, image::Rgb([32, 64, 96]));
        image
            .save(&source_path)
            .expect("source image should be saved");

        let prepared = prepare_model_capture(&dir, "bounded-default-test", &source_path)
            .expect("capture should scale");
        let pixel_size = prepared.pixel_size.expect("pixel size should be known");
        assert_eq!(pixel_size.width, 1440);
        assert_eq!(pixel_size.height, 810);
        assert_eq!(
            prepared.original_pixel_size.expect("source size").width,
            2560
        );
        assert_eq!(
            prepared.path.extension().and_then(|ext| ext.to_str()),
            Some("webp")
        );
        assert_eq!(prepared.format, ModelScreenshotFormat::Webp);
        assert_eq!(prepared.quality, 85);
        assert!(prepared.bytes.is_some_and(|bytes| bytes > 0));

        let _ = std::fs::remove_file(prepared.path);
        let _ = std::fs::remove_file(source_path);
        let _ = std::fs::remove_dir(dir);
    }

    #[test]
    fn prepares_model_capture_as_bounded_jpeg_when_requested() {
        let dir = temp_dir("jpeg");
        let source_path = dir.join("source.png");
        let image = image::RgbImage::from_pixel(2560, 1440, image::Rgb([32, 64, 96]));
        image
            .save(&source_path)
            .expect("source image should be saved");

        let prepared = prepare_model_capture_with_format(
            &dir,
            "bounded-jpeg-test",
            &source_path,
            ModelScreenshotFormat::Jpeg,
            (1440, 900),
            Some(85),
        )
        .expect("capture should scale");
        let pixel_size = prepared.pixel_size.expect("pixel size should be known");
        assert_eq!(pixel_size.width, 1440);
        assert_eq!(pixel_size.height, 810);
        assert_eq!(
            prepared.path.extension().and_then(|ext| ext.to_str()),
            Some("jpg")
        );
        assert_eq!(prepared.format, ModelScreenshotFormat::Jpeg);
        assert_eq!(prepared.quality, 85);
        assert!(prepared.bytes.is_some_and(|bytes| bytes > 0));

        let _ = std::fs::remove_file(prepared.path);
        let _ = std::fs::remove_file(source_path);
        let _ = std::fs::remove_dir(dir);
    }

    #[test]
    fn prepares_model_capture_as_bounded_webp() {
        let dir = temp_dir("webp");
        let source_path = dir.join("source.png");
        let image = image::RgbImage::from_pixel(2560, 1440, image::Rgb([32, 64, 96]));
        image
            .save(&source_path)
            .expect("source image should be saved");

        let prepared = prepare_model_capture_with_format(
            &dir,
            "bounded-webp-test",
            &source_path,
            ModelScreenshotFormat::Webp,
            (1440, 900),
            Some(80),
        )
        .expect("capture should scale");
        let pixel_size = prepared.pixel_size.expect("pixel size should be known");
        assert_eq!(pixel_size.width, 1440);
        assert_eq!(pixel_size.height, 810);
        assert_eq!(
            prepared.path.extension().and_then(|ext| ext.to_str()),
            Some("webp")
        );
        assert_eq!(prepared.format, ModelScreenshotFormat::Webp);
        assert_eq!(prepared.quality, 80);
        assert!(prepared.bytes.is_some_and(|bytes| bytes > 0));

        let _ = std::fs::remove_file(prepared.path);
        let _ = std::fs::remove_file(source_path);
        let _ = std::fs::remove_dir(dir);
    }

    #[test]
    fn prepares_model_capture_does_not_upscale_small_capture() {
        let dir = temp_dir("noupscale");
        let source_path = dir.join("source.png");
        // Smaller than the model bounds in both dimensions: must pass through at
        // native size rather than being upscaled to fill the box.
        let image = image::RgbImage::from_pixel(800, 600, image::Rgb([10, 20, 30]));
        image
            .save(&source_path)
            .expect("source image should be saved");

        let prepared = prepare_model_capture_with_format(
            &dir,
            "no-upscale-test",
            &source_path,
            ModelScreenshotFormat::Webp,
            (1440, 900),
            Some(85),
        )
        .expect("capture should pass through");
        let pixel_size = prepared.pixel_size.expect("pixel size should be known");
        assert_eq!(pixel_size.width, 800);
        assert_eq!(pixel_size.height, 600);

        let _ = std::fs::remove_file(prepared.path);
        let _ = std::fs::remove_file(source_path);
        let _ = std::fs::remove_dir(dir);
    }

    #[test]
    fn model_screenshot_format_parser_defaults_to_webp() {
        assert_eq!(
            model_screenshot_format_from_value(None),
            ModelScreenshotFormat::Webp
        );
        assert_eq!(
            model_screenshot_format_from_value(Some("webp")),
            ModelScreenshotFormat::Webp
        );
        assert_eq!(
            model_screenshot_format_from_value(Some("jpeg")),
            ModelScreenshotFormat::Jpeg
        );
        assert_eq!(
            model_screenshot_format_from_value(Some("jpg")),
            ModelScreenshotFormat::Jpeg
        );
        assert_eq!(
            model_screenshot_format_from_value(Some("nope")),
            ModelScreenshotFormat::Webp
        );
    }

    #[test]
    fn model_screenshot_bound_parser_rejects_unsafe_values() {
        assert_eq!(model_screenshot_bound_from_value(Some("1280"), 1440), 1280);
        assert_eq!(model_screenshot_bound_from_value(Some("63"), 1440), 1440);
        assert_eq!(model_screenshot_bound_from_value(Some("4097"), 1440), 1440);
        assert_eq!(model_screenshot_bound_from_value(Some("nope"), 1440), 1440);
        assert_eq!(model_screenshot_bound_from_value(None, 1440), 1440);
    }

    #[test]
    fn model_screenshot_quality_parser_rejects_unsafe_values() {
        assert_eq!(model_screenshot_quality_from_value(None, 85), 85);
        assert_eq!(model_screenshot_quality_from_value(Some("70"), 85), 70);
        assert_eq!(model_screenshot_quality_from_value(Some("0"), 85), 85);
        assert_eq!(model_screenshot_quality_from_value(Some("101"), 85), 85);
        assert_eq!(model_screenshot_quality_from_value(Some("nope"), 85), 85);
    }
}
