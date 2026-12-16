//! ScreenCaptureKit window and display capture.

mod content_cache;
mod pixels;
pub mod preview;
mod sck;

use sky_cua_platform::effect_trace::{Event as Mark, record};
use std::path::Path;
use std::time::Instant;

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{
    CaptureBackendKind, CaptureInfo, CaptureScope, CoordinateSpace, DisplayInfo, DisplayRef,
};

use crate::permissions::{self, Permission};
use crate::types::MacWindow;

/// What to capture.
#[derive(Debug, Clone)]
pub enum CaptureSource {
    /// One window's own content, independent of occlusion.
    Window {
        owner: MacWindow,
        children: Vec<MacWindow>,
    },
    /// One whole display.
    Display(DisplayInfo),
}

/// Captures `source`, prepares the model image through `sky-cua-capture`, and
/// returns a fully populated `CaptureInfo`: `coordinate_space` is
/// `StreamPixels`, `logical_rect` is the captured desktop rectangle in global
/// points, and `logical_to_pixel_scale` is derived with
/// `sky_cua_capture::update_model_capture_scale`.
///
/// Never blocks a tokio runtime thread on the capture callback.
pub async fn capture(
    snapshot_id: &str,
    source: CaptureSource,
    scope: CaptureScope,
    witness: Option<preview::Witness>,
) -> Result<PendingCapture, BackendError> {
    if !permissions::for_read().screen_capture {
        return Err(permissions::missing_permission_error(
            Permission::ScreenCapture,
        ));
    }
    record(0, Mark::CaptureStart);
    let mut owner_rect = None;
    let (frame, display) = match source {
        CaptureSource::Window { owner, children } => {
            let displays = crate::displays::enumerate_displays();
            let display = crate::windows::window_to_model(&owner, &displays).display;
            let frame = if children.is_empty() {
                sck::capture_window(owner.window_id, owner.pid).await?
            } else {
                let screen = displays
                    .iter()
                    .find(|d| {
                        display
                            .as_ref()
                            .is_some_and(|r| r.display_id == d.display_id)
                    })
                    .ok_or_else(|| {
                        BackendError::new(
                            BackendErrorCode::CaptureSourceGeometryMissing,
                            "no display for attached macOS dialog",
                        )
                    })?;
                owner_rect = Some(owner.bounds.clone());
                sck::capture_attached(&owner, &children, crate::displays::display_id(screen)?)
                    .await?
            };
            (frame, display)
        }
        CaptureSource::Display(display) => {
            let display_id = crate::displays::display_id(&display)?;
            (
                sck::capture_display(display_id).await?,
                Some(DisplayRef::from(&display)),
            )
        }
    };
    record(0, Mark::Frame);
    let dir = sky_cua_platform::capture_artifacts_dir();
    let mut info = build_capture_info(&dir, snapshot_id, frame, scope, display, witness).await?;
    if let Some(owner) = owner_rect {
        // Point conversion uses the union. Movement checks use the document.
        info.info.source_logical_rect = Some(owner);
    }
    Ok(info)
}

/// A `CaptureInfo` describing "no image" for snapshots taken with capture
/// disabled or after a capture failure.
#[must_use]
pub fn empty_capture() -> CaptureInfo {
    CaptureInfo {
        backend: CaptureBackendKind::ScreenCaptureKit,
        image_backend: None,
        capture_scope: CaptureScope::Unknown,
        display: None,
        coordinate_space: Some(CoordinateSpace::StreamPixels),
        stream_id: None,
        source_type: None,
        mapping_id: None,
        logical_rect: None,
        source_logical_rect: None,
        pixel_size: None,
        original_pixel_size: None,
        logical_to_pixel_scale: Some(1.0),
        screenshot_path: None,
        original_screenshot_path: None,
        model_image_format: None,
        model_image_quality: None,
        model_image_bytes: None,
        model_image_encode_ms: None,
    }
}

/// Keep the file owned while the blocking encoder or a concurrent AX read
/// may still outlive the caller's deadline.
pub(crate) struct PendingCapture {
    info: CaptureInfo,
    /// The live preview frame that every captured pixel equals.
    pub(crate) matched: Option<preview::Match>,
}

impl PendingCapture {
    pub(crate) fn finish(mut self) -> CaptureInfo {
        std::mem::replace(&mut self.info, empty_capture())
    }
}

impl Drop for PendingCapture {
    fn drop(&mut self) {
        if let Some(path) = &self.info.screenshot_path {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Converts the frame and writes the model image on the blocking pool, then
/// assembles the `CaptureInfo`.
///
/// Only the model image is written: no consumer reads a full-resolution raw
/// file, and encoding one (PNG at Retina sizes) would dominate capture
/// latency, so `original_screenshot_path` stays `None`.
async fn build_capture_info(
    captures_dir: &Path,
    snapshot_id: &str,
    frame: sck::CapturedFrame,
    capture_scope: CaptureScope,
    display: Option<DisplayRef>,
    witness: Option<preview::Witness>,
) -> Result<PendingCapture, BackendError> {
    let logical_rect = frame.logical_rect.clone();
    let timings = frame.timings;
    let captures_dir = captures_dir.to_path_buf();
    let snapshot = snapshot_id.to_owned();
    let (pending, convert_ms) = tokio::task::spawn_blocking(move || {
        let convert_started = Instant::now();
        let rgb = pixels::cg_image_to_rgb(&frame.image).map_err(|message| {
            BackendError::new(
                BackendErrorCode::Internal,
                format!("failed to read ScreenCaptureKit image: {message}"),
            )
        })?;
        drop(frame.image);
        let (width, height) = rgb.dimensions();
        if (width as usize, height as usize) != (frame.requested_width, frame.requested_height) {
            return Err(BackendError::new(
                BackendErrorCode::Internal,
                format!(
                    "ScreenCaptureKit returned a {width}x{height} image for a {}x{} request \
                     (scale {}); the pixels would not map onto the captured rectangle",
                    frame.requested_width, frame.requested_height, frame.point_pixel_scale
                ),
            ));
        }
        // Compare the pixels themselves, before lossy encoding.
        let matched = witness.and_then(|witness| witness.matches(&rgb));
        let convert_ms = convert_started.elapsed().as_millis();
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&captures_dir)
            .map_err(|e| {
                BackendError::new(
                    BackendErrorCode::Internal,
                    format!("create macOS capture directory: {e}"),
                )
            })?;
        record(0, Mark::EncodeStart);
        let model = sky_cua_capture::prepare_model_capture_from_image(
            &captures_dir,
            &snapshot,
            image::DynamicImage::ImageRgb8(rgb),
            None,
            None,
        )
        .inspect_err(|_| {
            // Encoding can fail after creating the file, before it returns a path.
            use sky_cua_capture::{
                ModelScreenshotFormat::{Jpeg, Webp},
                model_capture_output_path_for_format,
            };
            for format in [Jpeg, Webp] {
                let _ = std::fs::remove_file(model_capture_output_path_for_format(
                    &captures_dir,
                    &snapshot,
                    format,
                ));
            }
        })?;
        record(0, Mark::EncodeEnd);
        let mut capture = CaptureInfo {
            image_backend: Some(CaptureBackendKind::ScreenCaptureKit),
            capture_scope,
            display,
            source_logical_rect: Some(logical_rect.clone()),
            logical_rect: Some(logical_rect),
            ..empty_capture()
        };
        model.apply_to(&mut capture);
        let pending = PendingCapture {
            info: capture,
            matched,
        };
        Ok((pending, convert_ms))
    })
    .await
    .map_err(|error| {
        BackendError::new(
            BackendErrorCode::Internal,
            format!("macOS capture task failed to join cleanly: {error}"),
        )
    })??;
    tracing::debug!(
        snapshot_id,
        shareable_content_ms = timings.shareable_content.as_millis(),
        shareable_content_reused = timings.content_reused,
        screenshot_ms = timings.screenshot.as_millis(),
        convert_ms,
        encode_ms = pending.info.model_image_encode_ms,
        "macOS ScreenCaptureKit capture"
    );

    Ok(pending)
}

#[cfg(test)]
mod tests;
