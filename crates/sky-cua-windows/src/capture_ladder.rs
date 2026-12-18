use std::path::Path;

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{
    CaptureBackendKind, CaptureInfo, CaptureScope, CoordinateSpace, DiagnosticEntry, DisplayRef,
    RectF,
};

/// Maximum per-channel RGB value counted as a near-black pixel by [`detect_blank_rgb_frame`].
pub(crate) const BLANK_DARK_CHANNEL_MAX: u8 = 8;

/// Minimum per-channel RGB value counted as a near-white pixel by [`detect_blank_rgb_frame`].
pub(crate) const BLANK_LIGHT_CHANNEL_MIN: u8 = 247;

/// Minimum fraction of near-black or near-white pixels (995 per mille = 99.5%) required for
/// [`detect_blank_rgb_frame`] to classify a frame as blank.
pub(crate) const BLANK_THRESHOLD_PER_MILLE: usize = 995;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaptureBlankFrame {
    Black,
    White,
}

impl CaptureBlankFrame {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Black => "black",
            Self::White => "white",
        }
    }
}

/// Identifies the window, display, or virtual desktop targeted by a Windows capture attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CaptureTargetIdentity {
    pub scope: CaptureScope,
    pub hwnd: Option<usize>,
    pub window_title: Option<String>,
    pub display_id: Option<String>,
    pub width: u32,
    pub height: u32,
}

impl CaptureTargetIdentity {
    pub(crate) fn describe(&self) -> String {
        if let Some(hwnd) = self.hwnd {
            if let Some(title) = self
                .window_title
                .as_deref()
                .map(str::trim)
                .filter(|title| !title.is_empty())
            {
                return format!(
                    "window(hwnd=0x{hwnd:x}, title={title:?}, size={}x{})",
                    self.width, self.height
                );
            }
            return format!(
                "window(hwnd=0x{hwnd:x}, size={}x{})",
                self.width, self.height
            );
        }

        if let Some(display_id) = self
            .display_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            return format!(
                "display(id={display_id}, scope={}, size={}x{})",
                capture_scope_wire_name(&self.scope),
                self.width,
                self.height
            );
        }

        format!(
            "virtual_desktop(scope={}, size={}x{})",
            capture_scope_wire_name(&self.scope),
            self.width,
            self.height
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CaptureAttemptOutcome {
    Usable,
    Blank(CaptureBlankFrame),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CaptureAttemptRecord {
    pub backend: CaptureBackendKind,
    pub outcome: CaptureAttemptOutcome,
}

#[derive(Debug, Clone)]
pub(crate) struct CapturedFrame {
    pub image: image::RgbImage,
    pub logical_rect: Option<RectF>,
}

impl CapturedFrame {
    pub(crate) fn from_image(image: image::RgbImage) -> Self {
        Self {
            image,
            logical_rect: None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct LadderCaptureOutput {
    pub image: image::RgbImage,
    pub logical_rect: Option<RectF>,
    pub primary_backend: CaptureBackendKind,
    pub image_backend: CaptureBackendKind,
    pub blank_frame: Option<CaptureBlankFrame>,
    pub attempts: Vec<CaptureAttemptRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CaptureLadderFailure {
    pub target: CaptureTargetIdentity,
    pub attempts: Vec<CaptureAttemptRecord>,
}

impl CaptureLadderFailure {
    pub(crate) fn details(&self) -> String {
        format!(
            "target={} attempted={}",
            self.target.describe(),
            format_attempts(&self.attempts)
        )
    }

    pub(crate) fn to_diagnostic(&self) -> DiagnosticEntry {
        DiagnosticEntry {
            code: BackendErrorCode::Internal.as_str().to_string(),
            message: "Windows screenshot capture failed across all capture methods".to_string(),
            details: Some(self.details()),
        }
    }

    pub(crate) fn to_backend_error(&self) -> BackendError {
        BackendError::new(
            BackendErrorCode::Internal,
            format!(
                "Windows screenshot capture failed across all capture methods ({})",
                self.details()
            ),
        )
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PersistedCaptureOutput {
    pub capture: CaptureInfo,
    pub diagnostics: Vec<DiagnosticEntry>,
}

/// Classify a tightly packed 24-bit RGB buffer as blank when at least 99.5% (995 per mille)
/// of pixels are near-black (`R <= 8 && G <= 8 && B <= 8`) or near-white
/// (`R >= 247 && G >= 247 && B >= 247`).
///
/// This detector intentionally does not treat uniform non-black/non-white colors (such as solid
/// mid-gray) as blank, and returns `None` for empty or malformed slices whose length is not a
/// multiple of 3 bytes.
pub(crate) fn detect_blank_rgb_frame(rgb_pixels: &[u8]) -> Option<CaptureBlankFrame> {
    let (pixels, remainder) = rgb_pixels.as_chunks::<3>();
    if pixels.is_empty() || !remainder.is_empty() {
        return None;
    }

    let mut dark = 0usize;
    let mut light = 0usize;
    for &[red, green, blue] in pixels {
        if red <= BLANK_DARK_CHANNEL_MAX
            && green <= BLANK_DARK_CHANNEL_MAX
            && blue <= BLANK_DARK_CHANNEL_MAX
        {
            dark += 1;
        }
        if red >= BLANK_LIGHT_CHANNEL_MIN
            && green >= BLANK_LIGHT_CHANNEL_MIN
            && blue >= BLANK_LIGHT_CHANNEL_MIN
        {
            light += 1;
        }
    }

    let threshold =
        ((pixels.len() as u128) * (BLANK_THRESHOLD_PER_MILLE as u128)).div_ceil(1000) as usize;
    if dark >= threshold {
        Some(CaptureBlankFrame::Black)
    } else if light >= threshold {
        Some(CaptureBlankFrame::White)
    } else {
        None
    }
}

/// Execute the Windows capture ladder for `target`:
///
/// 1. Try GPU capture (`CaptureBackendKind::WindowsWgc`). If it returns non-blank pixels, return
///    immediately without calling the fallback.
/// 2. If GPU capture fails or returns a blank frame, run GDI fallback
///    (`CaptureBackendKind::WindowsGdi`) against the exact same target.
/// 3. If GDI returns usable pixels, return them and report `windows_gdi` as `image_backend`.
/// 4. If both paths return blank frames (or one returns blank and the other fails), return the
///    captured blank frame along with full attempt records so callers emit a structured
///    `CaptureFrameBlank` diagnostic.
/// 5. If both paths fail without producing pixels, return [`CaptureLadderFailure`].
pub(crate) fn run_capture_ladder<Primary, Fallback>(
    target: &CaptureTargetIdentity,
    primary: Primary,
    fallback: Fallback,
) -> Result<LadderCaptureOutput, CaptureLadderFailure>
where
    Primary: FnOnce(&CaptureTargetIdentity) -> Result<CapturedFrame, String>,
    Fallback: FnOnce(&CaptureTargetIdentity) -> Result<CapturedFrame, String>,
{
    let mut attempts = Vec::with_capacity(2);
    let mut primary_blank_frame: Option<(CapturedFrame, CaptureBlankFrame)> = None;

    match primary(target) {
        Ok(frame) => match detect_blank_rgb_frame(frame.image.as_raw()) {
            None => {
                attempts.push(CaptureAttemptRecord {
                    backend: CaptureBackendKind::WindowsWgc,
                    outcome: CaptureAttemptOutcome::Usable,
                });
                return Ok(LadderCaptureOutput {
                    image: frame.image,
                    logical_rect: frame.logical_rect,
                    primary_backend: CaptureBackendKind::WindowsWgc,
                    image_backend: CaptureBackendKind::WindowsWgc,
                    blank_frame: None,
                    attempts,
                });
            }
            Some(blank) => {
                attempts.push(CaptureAttemptRecord {
                    backend: CaptureBackendKind::WindowsWgc,
                    outcome: CaptureAttemptOutcome::Blank(blank),
                });
                primary_blank_frame = Some((frame, blank));
            }
        },
        Err(error) => {
            attempts.push(CaptureAttemptRecord {
                backend: CaptureBackendKind::WindowsWgc,
                outcome: CaptureAttemptOutcome::Failed(error),
            });
        }
    }

    match fallback(target) {
        Ok(frame) => {
            let blank_frame = detect_blank_rgb_frame(frame.image.as_raw());
            let outcome = match blank_frame {
                None => CaptureAttemptOutcome::Usable,
                Some(blank) => CaptureAttemptOutcome::Blank(blank),
            };
            attempts.push(CaptureAttemptRecord {
                backend: CaptureBackendKind::WindowsGdi,
                outcome,
            });
            Ok(LadderCaptureOutput {
                image: frame.image,
                logical_rect: frame.logical_rect,
                primary_backend: CaptureBackendKind::WindowsWgc,
                image_backend: CaptureBackendKind::WindowsGdi,
                blank_frame,
                attempts,
            })
        }
        Err(error) => {
            attempts.push(CaptureAttemptRecord {
                backend: CaptureBackendKind::WindowsGdi,
                outcome: CaptureAttemptOutcome::Failed(error),
            });
            if let Some((frame, blank)) = primary_blank_frame {
                Ok(LadderCaptureOutput {
                    image: frame.image,
                    logical_rect: frame.logical_rect,
                    primary_backend: CaptureBackendKind::WindowsWgc,
                    image_backend: CaptureBackendKind::WindowsWgc,
                    blank_frame: Some(blank),
                    attempts,
                })
            } else {
                Err(CaptureLadderFailure {
                    target: target.clone(),
                    attempts,
                })
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn build_ladder_diagnostics(
    target: &CaptureTargetIdentity,
    output: &LadderCaptureOutput,
    screenshot_path: Option<&str>,
) -> Vec<DiagnosticEntry> {
    build_ladder_diagnostics_parts(
        target,
        &output.primary_backend,
        &output.image_backend,
        output.blank_frame,
        &output.attempts,
        screenshot_path,
    )
}

fn build_ladder_diagnostics_parts(
    target: &CaptureTargetIdentity,
    primary_backend: &CaptureBackendKind,
    image_backend: &CaptureBackendKind,
    blank_frame: Option<CaptureBlankFrame>,
    attempts: &[CaptureAttemptRecord],
    screenshot_path: Option<&str>,
) -> Vec<DiagnosticEntry> {
    let mut diagnostics = Vec::new();
    let capture_method = capture_backend_wire_name(image_backend);
    let attempted = format_attempts(attempts);

    if let Some(blank) = blank_frame {
        let mut details = format!(
            "kind={} threshold=99.5% target={} capture_method={capture_method} attempted={attempted}",
            blank.as_str(),
            target.describe(),
        );
        if let Some(path) = screenshot_path {
            details.push_str(&format!(" path={path}"));
        }
        diagnostics.push(DiagnosticEntry {
            code: BackendErrorCode::CaptureFrameBlank.as_str().to_string(),
            message: "Windows screenshot appears blank after exhausting the capture ladder; GPU-accelerated, minimized, or protected surfaces may not be capturable".to_string(),
            details: Some(details),
        });
    } else if image_backend != primary_backend {
        diagnostics.push(DiagnosticEntry {
            code: BackendErrorCode::CaptureBackendDowngraded
                .as_str()
                .to_string(),
            message: format!(
                "Windows primary capture ({}) did not return a usable frame; fell back to {capture_method}",
                capture_backend_wire_name(primary_backend)
            ),
            details: Some(format!(
                "target={} capture_method={capture_method} attempted={attempted}",
                target.describe(),
            )),
        });
    }

    diagnostics
}

pub(crate) fn empty_capture_for_backend(backend: CaptureBackendKind) -> CaptureInfo {
    CaptureInfo {
        backend,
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

pub(crate) fn persist_ladder_capture(
    snapshot_id: &str,
    captures_dir: &Path,
    raw_path: &Path,
    target: &CaptureTargetIdentity,
    logical_rect: Option<RectF>,
    display: Option<DisplayRef>,
    output: LadderCaptureOutput,
) -> Result<PersistedCaptureOutput, BackendError> {
    let LadderCaptureOutput {
        image,
        logical_rect: captured_logical_rect,
        primary_backend,
        image_backend,
        blank_frame,
        attempts,
    } = output;
    let effective_logical_rect = captured_logical_rect.or(logical_rect);

    // Persist the raw full-resolution capture as PNG, then derive the bounded,
    // re-encoded model image from it. Coordinate remapping relies on the raw
    // size being reported as the original pixel size.
    image
        .save_with_format(raw_path, image::ImageFormat::Png)
        .map_err(|error| {
            BackendError::new(
                BackendErrorCode::Internal,
                format!(
                    "failed to write Windows raw screenshot {}: {error}",
                    raw_path.display()
                ),
            )
        })?;
    let model = sky_cua_capture::prepare_model_capture_from_image(
        captures_dir,
        snapshot_id,
        image::DynamicImage::ImageRgb8(image),
        Some(raw_path),
        None,
    )?;

    let mut capture = CaptureInfo {
        backend: primary_backend.clone(),
        image_backend: Some(image_backend.clone()),
        capture_scope: target.scope.clone(),
        display,
        source_logical_rect: effective_logical_rect.clone(),
        logical_rect: effective_logical_rect,
        ..empty_capture_for_backend(primary_backend.clone())
    };
    model.apply_to(&mut capture);

    let diagnostics = build_ladder_diagnostics_parts(
        target,
        &primary_backend,
        &image_backend,
        blank_frame,
        &attempts,
        capture.screenshot_path.as_deref(),
    );

    Ok(PersistedCaptureOutput {
        capture,
        diagnostics,
    })
}

pub(crate) fn capture_backend_wire_name(backend: &CaptureBackendKind) -> &'static str {
    match backend {
        CaptureBackendKind::PortalPipeWire => "portal_pipe_wire",
        CaptureBackendKind::PortalScreenshot => "portal_screenshot",
        CaptureBackendKind::X11 => "x11",
        CaptureBackendKind::WindowsWgc => "windows_wgc",
        CaptureBackendKind::WindowsGdi => "windows_gdi",
        CaptureBackendKind::ScreenCaptureKit => "screen_capture_kit",
        CaptureBackendKind::None => "none",
    }
}

fn capture_scope_wire_name(scope: &CaptureScope) -> &'static str {
    match scope {
        CaptureScope::PrimaryDisplay => "primary_display",
        CaptureScope::Display => "display",
        CaptureScope::Window => "window",
        CaptureScope::Unknown => "unknown",
    }
}

fn format_attempts(attempts: &[CaptureAttemptRecord]) -> String {
    attempts
        .iter()
        .map(|record| {
            let method = capture_backend_wire_name(&record.backend);
            match &record.outcome {
                CaptureAttemptOutcome::Usable => format!("{method}=usable"),
                CaptureAttemptOutcome::Blank(kind) => format!("{method}=blank({})", kind.as_str()),
                CaptureAttemptOutcome::Failed(reason) => {
                    let compact = reason.split_whitespace().collect::<Vec<_>>().join(" ");
                    format!("{method}=failed({compact})")
                }
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use sky_cua_platform::diagnostics::BackendErrorCode;
    use sky_cua_platform::model::{CaptureBackendKind, CaptureScope, CoordinateSpace, RectF};

    use super::{
        CaptureAttemptOutcome, CaptureBlankFrame, CaptureTargetIdentity, CapturedFrame,
        build_ladder_diagnostics, detect_blank_rgb_frame, persist_ladder_capture,
        run_capture_ladder,
    };

    fn edge_window_target() -> CaptureTargetIdentity {
        CaptureTargetIdentity {
            scope: CaptureScope::Window,
            hwnd: Some(0x12ab),
            window_title: Some("Microsoft Edge - Fixture".to_string()),
            display_id: Some("windows:\\\\.\\DISPLAY1".to_string()),
            width: 32,
            height: 24,
        }
    }

    fn usable_frame(width: u32, height: u32, seed: u8) -> image::RgbImage {
        image::RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([
                ((x as u8).wrapping_add(seed)).wrapping_mul(3),
                ((y as u8).wrapping_add(40)).wrapping_mul(5),
                ((x ^ y) as u8).wrapping_add(90),
            ])
        })
    }

    fn solid_frame(width: u32, height: u32, rgb: [u8; 3]) -> image::RgbImage {
        image::RgbImage::from_pixel(width, height, image::Rgb(rgb))
    }

    #[test]
    fn detects_black_and_white_blank_capture_frames() {
        let black = vec![0u8; 300];
        let white = vec![255u8; 300];

        assert_eq!(
            detect_blank_rgb_frame(&black),
            Some(CaptureBlankFrame::Black)
        );
        assert_eq!(
            detect_blank_rgb_frame(&white),
            Some(CaptureBlankFrame::White)
        );
    }

    #[test]
    fn rejects_empty_or_incomplete_capture_frames() {
        assert_eq!(detect_blank_rgb_frame(&[]), None);
        assert_eq!(detect_blank_rgb_frame(&[0, 0, 0, 0]), None);
        assert_eq!(detect_blank_rgb_frame(&[255; 5]), None);
    }

    #[test]
    fn blank_capture_frames_require_at_least_995_per_mille() {
        for (value, kind) in [
            (8, CaptureBlankFrame::Black),
            (247, CaptureBlankFrame::White),
        ] {
            let mut pixels = [value; 200 * 3];
            pixels[0] = 128;
            assert_eq!(detect_blank_rgb_frame(&pixels), Some(kind));
            pixels[3] = 128;
            assert_eq!(detect_blank_rgb_frame(&pixels), None);
        }
    }

    #[test]
    fn does_not_mark_varied_or_non_extreme_uniform_frames_as_blank() {
        let mut pixels = vec![0u8; 300];
        for (index, value) in pixels.iter_mut().enumerate() {
            *value = (index % 251) as u8;
        }
        assert_eq!(detect_blank_rgb_frame(&pixels), None);

        let gray = vec![128u8; 300];
        assert_eq!(detect_blank_rgb_frame(&gray), None);
    }

    #[test]
    fn ladder_returns_primary_wgc_frame_without_calling_gdi_when_usable() {
        let target = edge_window_target();
        let expected_pixels = usable_frame(target.width, target.height, 11);
        let fallback_called = RefCell::new(false);

        let output = run_capture_ladder(
            &target,
            |seen| {
                assert_eq!(seen, &target);
                Ok(CapturedFrame::from_image(expected_pixels.clone()))
            },
            |_| {
                *fallback_called.borrow_mut() = true;
                panic!("GDI fallback must not run when WGC returns usable pixels");
            },
        )
        .expect("primary WGC capture should succeed");

        assert!(!*fallback_called.borrow());
        assert_eq!(output.primary_backend, CaptureBackendKind::WindowsWgc);
        assert_eq!(output.image_backend, CaptureBackendKind::WindowsWgc);
        assert_eq!(output.blank_frame, None);
        assert_eq!(output.image, expected_pixels);
        assert_eq!(output.attempts.len(), 1);
        assert_eq!(output.attempts[0].backend, CaptureBackendKind::WindowsWgc);
        assert_eq!(output.attempts[0].outcome, CaptureAttemptOutcome::Usable);
        assert!(build_ladder_diagnostics(&target, &output, None).is_empty());
    }

    #[test]
    fn ladder_falls_back_to_gdi_for_same_target_when_wgc_fails() {
        let target = edge_window_target();
        let expected_gdi = usable_frame(target.width, target.height, 37);
        let seen_targets = RefCell::new(Vec::new());

        let output = run_capture_ladder(
            &target,
            |seen| {
                seen_targets.borrow_mut().push(seen.clone());
                Err("WGC CreateForWindow denied (E_ACCESSDENIED)".to_string())
            },
            |seen| {
                seen_targets.borrow_mut().push(seen.clone());
                Ok(CapturedFrame::from_image(expected_gdi.clone()))
            },
        )
        .expect("GDI fallback should supply usable pixels");

        assert_eq!(
            seen_targets.borrow().as_slice(),
            &[target.clone(), target.clone()]
        );
        assert_eq!(output.primary_backend, CaptureBackendKind::WindowsWgc);
        assert_eq!(output.image_backend, CaptureBackendKind::WindowsGdi);
        assert_eq!(output.blank_frame, None);
        assert_eq!(output.image, expected_gdi);
        assert_eq!(output.attempts.len(), 2);

        let diagnostics = build_ladder_diagnostics(&target, &output, None);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].code,
            BackendErrorCode::CaptureBackendDowngraded.as_str()
        );
        let details = diagnostics[0].details.as_deref().unwrap_or("");
        assert!(details.contains("hwnd=0x12ab"));
        assert!(details.contains("Microsoft Edge - Fixture"));
        assert!(details.contains("capture_method=windows_gdi"));
        assert!(details.contains("windows_wgc=failed("));
        assert!(details.contains("windows_gdi=usable"));
    }

    #[test]
    fn ladder_falls_back_to_gdi_for_same_target_when_wgc_frame_is_blank() {
        let target = edge_window_target();
        let blank_wgc = solid_frame(target.width, target.height, [0, 0, 0]);
        let usable_gdi = usable_frame(target.width, target.height, 55);
        let seen_targets = RefCell::new(Vec::new());

        let output = run_capture_ladder(
            &target,
            |seen| {
                seen_targets.borrow_mut().push(seen.clone());
                Ok(CapturedFrame::from_image(blank_wgc.clone()))
            },
            |seen| {
                seen_targets.borrow_mut().push(seen.clone());
                Ok(CapturedFrame::from_image(usable_gdi.clone()))
            },
        )
        .expect("GDI fallback should recover from a blank WGC frame");

        assert_eq!(
            seen_targets.borrow().as_slice(),
            &[target.clone(), target.clone()]
        );
        assert_eq!(output.primary_backend, CaptureBackendKind::WindowsWgc);
        assert_eq!(output.image_backend, CaptureBackendKind::WindowsGdi);
        assert_eq!(output.blank_frame, None);
        assert_eq!(output.image, usable_gdi);

        let diagnostics = build_ladder_diagnostics(&target, &output, None);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].code,
            BackendErrorCode::CaptureBackendDowngraded.as_str()
        );
        let details = diagnostics[0].details.as_deref().unwrap_or("");
        assert!(details.contains("windows_wgc=blank(black)"));
        assert!(details.contains("windows_gdi=usable"));
    }

    #[test]
    fn ladder_reports_structured_blank_diagnostic_when_both_paths_return_blank() {
        let target = edge_window_target();
        let blank_wgc = solid_frame(target.width, target.height, [2, 2, 2]);
        let blank_gdi = solid_frame(target.width, target.height, [252, 252, 252]);

        let output = run_capture_ladder(
            &target,
            |_| Ok(CapturedFrame::from_image(blank_wgc)),
            |_| Ok(CapturedFrame::from_image(blank_gdi)),
        )
        .expect("blank frames still return an inspectable image");

        assert_eq!(output.image_backend, CaptureBackendKind::WindowsGdi);
        assert_eq!(output.blank_frame, Some(CaptureBlankFrame::White));

        let diagnostics = build_ladder_diagnostics(&target, &output, Some("/tmp/snap.webp"));
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].code,
            BackendErrorCode::CaptureFrameBlank.as_str()
        );
        let details = diagnostics[0].details.as_deref().unwrap_or("");
        assert!(details.contains("kind=white"));
        assert!(details.contains("threshold=99.5%"));
        assert!(details.contains("hwnd=0x12ab"));
        assert!(details.contains("Microsoft Edge - Fixture"));
        assert!(details.contains("capture_method=windows_gdi"));
        assert!(details.contains("windows_wgc=blank(black)"));
        assert!(details.contains("windows_gdi=blank(white)"));
        assert!(details.contains("path=/tmp/snap.webp"));
    }

    #[test]
    fn ladder_preserves_blank_wgc_frame_when_gdi_fallback_errors() {
        let target = edge_window_target();
        let blank_wgc = solid_frame(target.width, target.height, [0, 0, 0]);

        let output = run_capture_ladder(
            &target,
            |_| Ok(CapturedFrame::from_image(blank_wgc)),
            |_| Err("PrintWindow returned 0".to_string()),
        )
        .expect("should preserve blank WGC frame when GDI errors");

        assert_eq!(output.image_backend, CaptureBackendKind::WindowsWgc);
        assert_eq!(output.blank_frame, Some(CaptureBlankFrame::Black));

        let diagnostics = build_ladder_diagnostics(&target, &output, None);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].code,
            BackendErrorCode::CaptureFrameBlank.as_str()
        );
        let details = diagnostics[0].details.as_deref().unwrap_or("");
        assert!(details.contains("capture_method=windows_wgc"));
        assert!(details.contains("windows_wgc=blank(black)"));
        assert!(details.contains("windows_gdi=failed(PrintWindow returned 0)"));
    }

    #[test]
    fn ladder_returns_structured_failure_when_both_paths_error() {
        let target = edge_window_target();
        let failure = run_capture_ladder(
            &target,
            |_| Err("WGC timed out waiting for frame".to_string()),
            |_| Err("PrintWindow returned 0".to_string()),
        )
        .expect_err("both failing paths must return CaptureLadderFailure");

        let diagnostic = failure.to_diagnostic();
        assert_eq!(diagnostic.code, BackendErrorCode::Internal.as_str());
        let details = diagnostic.details.as_deref().unwrap_or("");
        assert!(details.contains("hwnd=0x12ab"));
        assert!(details.contains("Microsoft Edge - Fixture"));
        assert!(details.contains("windows_wgc=failed(WGC timed out waiting for frame)"));
        assert!(details.contains("windows_gdi=failed(PrintWindow returned 0)"));

        let error = failure.to_backend_error();
        assert_eq!(error.code, BackendErrorCode::Internal.as_str());
        assert!(error.message.contains("hwnd=0x12ab"));
        assert!(error.message.contains("windows_wgc=failed("));
        assert!(error.message.contains("windows_gdi=failed("));
    }

    #[test]
    fn persist_ladder_capture_reports_supplying_backend_and_path_in_diagnostics() {
        let dir = std::env::temp_dir().join(sky_cua_platform::new_snapshot_id());
        std::fs::create_dir(&dir).unwrap();
        let raw_path = dir.join("snap-fallback.png");
        let target = edge_window_target();
        let logical_rect = Some(RectF {
            x: 100.0,
            y: 50.0,
            width: f64::from(target.width),
            height: f64::from(target.height),
            space: CoordinateSpace::DesktopLogical,
        });

        let fallback_output = run_capture_ladder(
            &target,
            |_| Err("WGC unavailable in session".to_string()),
            |_| {
                Ok(CapturedFrame::from_image(usable_frame(
                    target.width,
                    target.height,
                    9,
                )))
            },
        )
        .unwrap();
        let persisted = persist_ladder_capture(
            "snap-fallback",
            &dir,
            &raw_path,
            &target,
            logical_rect.clone(),
            None,
            fallback_output,
        )
        .unwrap();
        assert_eq!(persisted.capture.backend, CaptureBackendKind::WindowsWgc);
        assert_eq!(
            persisted.capture.image_backend,
            Some(CaptureBackendKind::WindowsGdi)
        );
        assert_eq!(persisted.capture.logical_rect, logical_rect);
        assert!(persisted.capture.screenshot_path.is_some());
        assert_eq!(persisted.diagnostics.len(), 1);
        assert_eq!(
            persisted.diagnostics[0].code,
            BackendErrorCode::CaptureBackendDowngraded.as_str()
        );

        let wgc_raw_path = dir.join("snap-wgc-dwm.png");
        let dwm_rect = RectF {
            x: 107.0,
            y: 50.0,
            width: 18.0,
            height: 17.0,
            space: CoordinateSpace::DesktopLogical,
        };
        let wgc_output = run_capture_ladder(
            &target,
            |_| {
                Ok(CapturedFrame {
                    image: usable_frame(18, 17, 21),
                    logical_rect: Some(dwm_rect.clone()),
                })
            },
            |_| panic!("GDI fallback must not run when WGC succeeds"),
        )
        .unwrap();
        let persisted_wgc = persist_ladder_capture(
            "snap-wgc-dwm",
            &dir,
            &wgc_raw_path,
            &target,
            logical_rect.clone(),
            None,
            wgc_output,
        )
        .unwrap();
        assert_eq!(
            persisted_wgc.capture.image_backend,
            Some(CaptureBackendKind::WindowsWgc)
        );
        assert_eq!(persisted_wgc.capture.logical_rect, Some(dwm_rect.clone()));
        assert_eq!(persisted_wgc.capture.source_logical_rect, Some(dwm_rect));
        assert_eq!(persisted_wgc.capture.logical_to_pixel_scale, Some(1.0));
        assert!(persisted_wgc.diagnostics.is_empty());

        let blank_raw_path = dir.join("snap-blank.png");
        let blank_output = run_capture_ladder(
            &target,
            |_| Err("WGC unavailable in session".to_string()),
            |_| {
                Ok(CapturedFrame::from_image(solid_frame(
                    target.width,
                    target.height,
                    [0, 0, 0],
                )))
            },
        )
        .unwrap();
        let persisted_blank = persist_ladder_capture(
            "snap-blank",
            &dir,
            &blank_raw_path,
            &target,
            logical_rect,
            None,
            blank_output,
        )
        .unwrap();
        assert_eq!(persisted_blank.diagnostics.len(), 1);
        assert_eq!(
            persisted_blank.diagnostics[0].code,
            BackendErrorCode::CaptureFrameBlank.as_str()
        );
        let details = persisted_blank.diagnostics[0].details.as_deref().unwrap();
        assert!(details.contains("path="));
        assert!(details.contains("hwnd=0x12ab"));
        assert!(details.contains("capture_method=windows_gdi"));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn target_identity_formats_display_and_virtual_desktop_targets() {
        let display_target = CaptureTargetIdentity {
            scope: CaptureScope::PrimaryDisplay,
            hwnd: None,
            window_title: None,
            display_id: Some("windows:\\\\.\\DISPLAY1".to_string()),
            width: 1920,
            height: 1080,
        };
        assert_eq!(
            display_target.describe(),
            "display(id=windows:\\\\.\\DISPLAY1, scope=primary_display, size=1920x1080)"
        );

        let virtual_target = CaptureTargetIdentity {
            scope: CaptureScope::Unknown,
            hwnd: None,
            window_title: None,
            display_id: None,
            width: 3840,
            height: 1080,
        };
        assert_eq!(
            virtual_target.describe(),
            "virtual_desktop(scope=unknown, size=3840x1080)"
        );
    }
}
