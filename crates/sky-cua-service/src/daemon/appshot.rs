use sky_cua_platform::effect_trace::{Event as Mark, record};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::Utc;
use sha2::{Digest, Sha256};
use sky_cua_platform::model::{
    AppShotAccessibilityStatus, AppShotActionSnapshot, AppShotApplication, AppShotCapture,
    AppShotCaptureFlags, AppShotCaptureResult, AppShotConsistency, AppShotCoverage,
    AppShotEnvelope, AppShotImage, AppShotTrigger, AppStateSnapshot, CaptureScope,
    CaptureScreenMode, ContentPersistence, ContentRef, ContentSource, ElementNode,
    ModelImageFormat, ObservationCause, ObservationConfidence, ObservationMark, ObservationStatus,
    SemanticBackendKind, ServiceResponse, WindowInfo, WindowTarget,
};
use sky_cua_platform::{appshot_artifacts_dir_with_env, capture_artifacts_dir_with_env};

use super::observation::{Candidate, WindowRead, stale, torn};
use super::*;

const APPSHOT_TTL: Duration = Duration::from_secs(60 * 60);
const MAX_AX_TEXT_BYTES: usize = 1_000_000;
const MAX_CLEANUP_ENTRIES: usize = 128;
const MAX_ARTIFACT_BYTES: u64 = 64 * 1024 * 1024;

/// A completed AppShot capture that is not yet published: its snapshot is not
/// the current action snapshot, and dropping it removes its artifact and
/// native references.
pub(super) struct PreparedAppShot<'a> {
    pub(super) result: AppShotCaptureResult,
    snapshot: AppStateSnapshot,
    artifact: PersistedArtifactGuard,
    candidate: Candidate<'a>,
    observed: Option<(ObservationMark, ObservationStatus)>,
}

impl ServiceDaemon {
    pub(super) async fn handle_appshot_capture(
        &self,
        request_id: String,
        target: Option<WindowTarget>,
        frontmost: bool,
        flags: AppShotCaptureFlags,
    ) -> ServiceResponse {
        match self
            .prepare_appshot_capture(request_id, target, frontmost, flags)
            .await
        {
            Ok(prepared) => ServiceResponse::AppShotCapture {
                result: Box::new(self.publish_appshot(prepared).await),
            },
            Err(error) => error_response(error.code, error.message),
        }
    }

    /// Captures an AppShot and restores the overlay, without publishing it.
    pub(super) async fn prepare_appshot_capture(
        &self,
        request_id: String,
        target: Option<WindowTarget>,
        frontmost: bool,
        flags: AppShotCaptureFlags,
    ) -> Result<PreparedAppShot<'_>, BackendError> {
        let deadline = tokio::time::Instant::now() + self.desktop_request_deadline;
        let cancellation = CuaCancellation::new();
        self.prepare_appshot_until(
            request_id,
            target,
            frontmost,
            flags,
            deadline,
            &cancellation,
        )
        .await
    }

    pub(super) async fn prepare_appshot_until(
        &self,
        request_id: String,
        target: Option<WindowTarget>,
        frontmost: bool,
        flags: AppShotCaptureFlags,
        deadline: tokio::time::Instant,
        cancellation: &CuaCancellation,
    ) -> Result<PreparedAppShot<'_>, BackendError> {
        if let Err(message) = validate_request_id(&request_id) {
            return Err(BackendError::new(BackendErrorCode::InvalidRequest, message));
        }
        if target.is_some() == frontmost {
            return Err(BackendError::new(
                BackendErrorCode::InvalidRequest,
                "appshot_capture requires exactly one target selector: target or frontmost=true",
            ));
        }

        debug!(
            request_id,
            target = ?target,
            frontmost,
            include_ax_text = flags.include_ax_text,
            "handling appshot_capture request"
        );
        record(0, Mark::BarrierStart);
        let guard = self.overlay.lock().await.prepare_for_capture();
        record(0, Mark::BarrierEnd);
        let capture = self
            .with_desktop_deadline_until(
                deadline,
                // Reads hold whole snapshots. Keep them off the caller's stack.
                Box::pin(self.observe_window(
                    target,
                    flags.include_ax_text,
                    deadline,
                    cancellation,
                )),
            )
            .await;

        let mut overlay = self.overlay.lock().await;
        let WindowRead {
            mut snapshot,
            window,
            ax_read_succeeded,
            mut sources,
            candidate,
            mut observed,
        } = match capture {
            Ok(read) => read,
            Err(error) => {
                overlay.restore_after_capture(guard);
                return Err(error);
            }
        };
        snapshot
            .diagnostics
            .extend(guard.diagnostics.iter().cloned());
        let source = screenshot_path(&snapshot);
        overlay.apply_to_snapshot(&mut snapshot);
        let mut undrawn_frame = None;
        if source != screenshot_path(&snapshot)
            && let Some((_, status)) = &mut observed
        {
            // The drawn cursor was not part of the image that was checked.
            status.confidence = ObservationConfidence::Unverified;
            if !status.causes.contains(&ObservationCause::FrameUnconfirmed) {
                status.causes.push(ObservationCause::FrameUnconfirmed);
                undrawn_frame = source;
            }
        }
        snapshot
            .diagnostics
            .extend(overlay.restore_after_capture(guard));
        drop(overlay);

        // A synthesized cursor can replace the source with a sibling image.
        sources.track(&snapshot);
        let mut status = observed.as_ref().map(|(_, status)| status.clone());
        let artifacts = appshot_artifacts_dir_with_env(&self.env);
        let (result, snapshot, artifact) = self
            .with_desktop_deadline_until(deadline, async move {
                tokio::task::spawn_blocking(move || {
                    let _sources = sources;
                    if let (Some(status), Some(frame)) = (&mut status, undrawn_frame) {
                        status.undrawn_frame_sha256 = sha256_file(Path::new(&frame)).ok();
                    }
                    let (result, artifact) = appshot_result(
                        &artifacts,
                        &request_id,
                        &snapshot,
                        &window,
                        flags.include_ax_text,
                        ax_read_succeeded,
                        status,
                    )?;
                    if let Some(capture) = snapshot.capture.as_mut() {
                        capture.screenshot_path = Some(result.image.path.clone());
                        capture.original_screenshot_path = None;
                    }
                    Ok((result, snapshot, artifact))
                })
                .await
                .map_err(|error| {
                    BackendError::new(
                        BackendErrorCode::Internal,
                        format!("AppShot artifact worker failed: {error}"),
                    )
                })?
            })
            .await?;
        // A detached worker can outlive the deadline. Only the waiting
        // request may publish the file and replace the action snapshot.
        let prepared = PreparedAppShot {
            result,
            snapshot,
            artifact,
            candidate,
            observed,
        };
        if let Some((mark, _)) = &prepared.observed {
            let lost = self
                .with_desktop_deadline_until(deadline, async {
                    Ok(mark.lost(self.backend.sample_observation(mark).await.as_ref()))
                })
                .await?;
            if let Some(cause) = lost {
                return Err(stale(cause));
            }
        }
        Ok(prepared)
    }

    /// Makes a prepared capture's snapshot current and keeps its artifact.
    pub(super) async fn publish_appshot(
        &self,
        prepared: PreparedAppShot<'_>,
    ) -> AppShotCaptureResult {
        let PreparedAppShot {
            result,
            snapshot,
            mut artifact,
            candidate,
            observed,
        } = prepared;
        let mut snapshots = self.snapshots.lock().await;
        match observed {
            Some((mark, status)) => snapshots.store_observed(snapshot, mark, status.reuse),
            None => snapshots.store(snapshot),
        }
        drop(snapshots);
        candidate.commit();
        artifact.disarm();
        result
    }

    pub(super) async fn resolve_appshot_window(
        &self,
        target: Option<WindowTarget>,
    ) -> Result<WindowInfo, BackendError> {
        if let Some(target) = target {
            let exact = self.backend.resolve_window_target(&target).await?;
            // A backend may resolve by window ID alone. Check the owner too.
            if cfg!(target_os = "macos") && target.pid.is_some() && target.pid != exact.pid {
                return Err(BackendError::new(
                    BackendErrorCode::InvalidRequest,
                    "AppShot window does not belong to the requested PID",
                ));
            }
            Ok(exact)
        } else {
            self.backend.focused_window().await?.ok_or_else(|| {
                BackendError::new(
                    BackendErrorCode::InvalidRequest,
                    "frontmost AppShot capture could not resolve a focused window",
                )
            })
        }
    }

    pub(super) async fn read_appshot_window(
        &self,
        window: WindowInfo,
        include_ax: bool,
    ) -> Result<WindowRead<'_>, BackendError> {
        // macOS retains the window and sheet under the snapshot ID. Read the
        // tree and pixels against one inventory and one retained observation.
        let combined = cfg!(target_os = "macos") && include_ax;
        let mut snapshot = if combined {
            self.backend
                .get_app_state_for_window(&window, CaptureScreenMode::Always)
                .await?
        } else {
            self.backend
                .screenshot(
                    Some(WindowTarget {
                        window_id: Some(window.window_id.clone()),
                        // The pixel-only path resolves its own inventory before capture.
                        #[cfg(target_os = "macos")]
                        pid: window.pid,
                        ..Default::default()
                    }),
                    None,
                )
                .await?
        };
        let mut sources = CaptureArtifactGuard::new(&self.env);
        sources.track(&snapshot);
        let candidate = self.candidate(&snapshot);
        let capture = snapshot.capture.as_ref().ok_or_else(|| {
            BackendError::new(
                BackendErrorCode::Internal,
                "AppShot capture did not return capture metadata",
            )
        })?;
        if capture.capture_scope != CaptureScope::Window {
            return Err(BackendError::new(
                BackendErrorCode::CaptureBackendDowngraded,
                format!(
                    "AppShot requires a target-window crop; backend returned {:?}",
                    capture.capture_scope
                ),
            ));
        }
        let ax_read_succeeded = if !include_ax {
            snapshot.elements.clear();
            false
        } else if combined {
            ax_available(&snapshot.diagnostics)
        } else {
            match self
                .backend
                .get_app_state_for_window(&window, CaptureScreenMode::Never)
                .await
            {
                Ok(ax) => {
                    let available = ax_available(&ax.diagnostics);
                    snapshot.elements = ax.elements;
                    snapshot.diagnostics.extend(ax.diagnostics);
                    available
                }
                Err(error) => {
                    snapshot.diagnostics.push(error.diagnostic());
                    false
                }
            }
        };
        #[cfg(target_os = "macos")]
        if capture.backend == sky_cua_platform::model::CaptureBackendKind::ScreenCaptureKit {
            if !snapshot.focused_app.as_ref().is_some_and(|app| {
                window.pid.is_some()
                    && app.pid == window.pid
                    && app.window_handle.as_deref() == Some(window.window_id.as_str())
            }) || capture
                .source_logical_rect
                .as_ref()
                .zip(window.bounds.as_ref())
                .is_some_and(|(source, owner)| source != owner)
            {
                return Err(BackendError::new(
                    BackendErrorCode::SnapshotStale,
                    "macOS AppShot owner or frame changed during capture",
                ));
            }
            sky_cua_macos::coords::project_element_bounds(&mut snapshot.elements, capture)?;
        }
        Ok(WindowRead {
            snapshot,
            window,
            ax_read_succeeded,
            sources,
            candidate,
            observed: None,
        })
    }
}

fn screenshot_path(snapshot: &AppStateSnapshot) -> Option<String> {
    snapshot.capture.as_ref()?.screenshot_path.clone()
}

/// Whether the tree was read in full. Says nothing about its age.
pub(super) fn semantics_complete(diagnostics: &[sky_cua_platform::model::DiagnosticEntry]) -> bool {
    !diagnostics.iter().any(|diagnostic| {
        matches!(
            diagnostic.code.as_str(),
            "AccessibilityUnavailable"
                | "AccessibilityCoverageLimited"
                | "AccessibilityTreeTimedOut"
                | "AccessibilityTreeTruncated"
                | "AccessibilityWebContentMissing"
                | "AccessibilityWebActionsMissing"
        )
    })
}

fn ax_available(diagnostics: &[sky_cua_platform::model::DiagnosticEntry]) -> bool {
    !diagnostics.iter().any(|d| {
        matches!(
            d.code.as_str(),
            "AccessibilityUnavailable" | "AccessibilityCoverageLimited"
        )
    })
}

pub(crate) fn validate_request_id(request_id: &str) -> Result<(), &'static str> {
    if request_id.is_empty() || request_id.len() > 128 {
        return Err("request_id must contain between 1 and 128 characters");
    }
    if request_id.starts_with('.')
        || !request_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(
            "request_id may contain only ASCII letters, digits, '-', '_', and '.', and may not start with '.'",
        );
    }
    Ok(())
}

pub(crate) fn persist_image(
    root: &Path,
    request_id: &str,
    source: &Path,
    format: Option<ModelImageFormat>,
) -> io::Result<(PathBuf, u64, &'static str)> {
    create_private_dir(root)?;
    cleanup_expired(root, SystemTime::now());

    let source_extension = source
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    let (extension, mime_type) = match (format, source_extension.as_deref()) {
        (Some(ModelImageFormat::Jpeg), _) | (None, Some("jpg" | "jpeg")) => ("jpg", "image/jpeg"),
        (None, Some("png")) => ("png", "image/png"),
        (Some(ModelImageFormat::Webp), _) | (None, _) => ("webp", "image/webp"),
    };
    // Request ids are caller-controlled and may be reused after a response is
    // lost. Suffix every artifact with a fresh id so a live ContentRef can
    // never be overwritten by a later capture.
    let artifact_id = format!(
        "{request_id}-{}",
        sky_cua_platform::snapshot::new_snapshot_id()
    );
    let destination = root.join(format!("{artifact_id}.{extension}"));
    let temporary = root.join(format!(".{artifact_id}.tmp"));
    let _cleanup = PersistedArtifactGuard::new(temporary.clone());
    record(0, Mark::CopyStart);
    let size = fs::copy(source, &temporary)?;
    record(0, Mark::CopyEnd);
    if size == 0 || size > MAX_ARTIFACT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "captured AppShot image size {size} is outside the 1-{MAX_ARTIFACT_BYTES} byte range"
            ),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&temporary, &destination)?;
    Ok((destination, size, mime_type))
}

pub(crate) fn ax_text(elements: &[ElementNode]) -> Option<String> {
    let mut output = String::new();
    'elements: for element in elements {
        let fields = [
            element.name.as_deref(),
            element.value.as_deref(),
            element
                .text
                .as_ref()
                .and_then(|text| text.content.as_deref()),
        ];
        let mut appended = Vec::new();
        for field in fields.into_iter().flatten() {
            let field = field.trim();
            if field.is_empty() || appended.contains(&field) {
                continue;
            }
            let separator = if appended.is_empty() {
                if output.is_empty() { "" } else { "\n" }
            } else {
                "\t"
            };
            if !append_bounded(&mut output, separator) || !append_bounded(&mut output, field) {
                break 'elements;
            }
            appended.push(field);
        }
    }
    (!output.is_empty()).then_some(output)
}

fn floor_char_boundary(value: &str, index: usize) -> usize {
    let mut boundary = index.min(value.len());
    while !value.is_char_boundary(boundary) {
        boundary -= 1;
    }
    boundary
}

fn append_bounded(output: &mut String, value: &str) -> bool {
    let remaining = MAX_AX_TEXT_BYTES.saturating_sub(output.len());
    if remaining == 0 {
        return false;
    }
    let end = floor_char_boundary(value, remaining);
    output.push_str(&value[..end]);
    end == value.len()
}

fn cleanup_expired(root: &Path, now: SystemTime) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut deleted = 0;
    for entry in entries.flatten() {
        if deleted >= MAX_CLEANUP_ENTRIES {
            break;
        }
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let expired = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= APPSHOT_TTL);
        if expired && fs::remove_file(path).is_ok() {
            deleted += 1;
        }
    }
}

fn appshot_result(
    artifacts: &Path,
    request_id: &str,
    snapshot: &AppStateSnapshot,
    window: &WindowInfo,
    include_ax_text: bool,
    ax_read_succeeded: bool,
    observation: Option<ObservationStatus>,
) -> Result<(AppShotCaptureResult, PersistedArtifactGuard), BackendError> {
    let capture = snapshot.capture.as_ref().ok_or_else(|| {
        BackendError::new(
            BackendErrorCode::Internal,
            "AppShot capture metadata was unavailable",
        )
    })?;
    let dimensions = capture.pixel_size.clone().ok_or_else(|| {
        BackendError::new(
            BackendErrorCode::Internal,
            "AppShot capture did not report image dimensions",
        )
    })?;
    let ax_text = (include_ax_text && ax_read_succeeded)
        .then(|| ax_text(&snapshot.elements))
        .flatten();
    let ax_status = appshot_ax_status(
        include_ax_text,
        ax_read_succeeded,
        snapshot.environment.semantic_backend.clone(),
        ax_text.is_some(),
    );
    let (appshot, artifact) = desktop_appshot_envelope(
        artifacts,
        request_id,
        snapshot,
        window,
        capture,
        &ax_status,
        observation,
    )?;
    let path = &artifact.path;
    let focused = snapshot.focused_app.as_ref();
    let focused_is_target = focused.is_some_and(|app| {
        window.pid.is_some() && window.pid == app.pid
            || window.app_id.as_deref() == Some(app.app_id.as_str())
            || window.title.is_some() && window.title.as_deref() == app.window_title.as_deref()
    });

    let result = AppShotCaptureResult {
        request_id: request_id.to_string(),
        application: AppShotApplication {
            name: window
                .wm_class
                .clone()
                .or_else(|| window.app_id.clone())
                .or_else(|| {
                    focused
                        .filter(|_| focused_is_target)
                        .map(|app| app.name.clone())
                })
                .unwrap_or_else(|| "Unknown application".to_string()),
            app_id: window.app_id.clone().or_else(|| {
                focused
                    .filter(|_| focused_is_target)
                    .map(|app| app.app_id.clone())
            }),
            desktop_file_id: focused
                .filter(|_| focused_is_target)
                .and_then(|app| app.desktop_file_id.clone()),
            pid: window.pid.or_else(|| {
                focused
                    .filter(|_| focused_is_target)
                    .and_then(|app| app.pid)
            }),
            window_id: Some(window.window_id.clone()),
            window_title: window.title.clone().or_else(|| {
                focused
                    .filter(|_| focused_is_target)
                    .and_then(|app| app.window_title.clone())
            }),
        },
        image: AppShotImage {
            path: path.display().to_string(),
            mime_type: appshot.image.mime_type.clone(),
            size_bytes: appshot.image.size_bytes,
            dimensions,
        },
        ax_status,
        ax_text,
        capture_scope: capture.capture_scope.clone(),
        capture_backend: capture.backend.clone(),
        image_backend: capture.image_backend.clone(),
        display: capture.display.clone(),
        diagnostics: snapshot.diagnostics.clone(),
        appshot: Some(Box::new(appshot)),
    };
    Ok((result, artifact))
}

/// Build the universal desktop AppShot envelope from an exact-window capture.
/// The private artifact is persisted once and referenced by ContentRef; no
/// second screenshot is taken, keeping pixels and semantics on one snapshot.
fn desktop_appshot_envelope(
    artifacts: &Path,
    request_id: &str,
    snapshot: &AppStateSnapshot,
    window: &WindowInfo,
    capture: &CaptureInfo,
    ax_status: &AppShotAccessibilityStatus,
    observation: Option<ObservationStatus>,
) -> Result<(AppShotEnvelope, PersistedArtifactGuard), BackendError> {
    let source = capture
        .screenshot_path
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| {
            BackendError::new(
                BackendErrorCode::Internal,
                "AppShot capture did not produce an inspection image path",
            )
        })?;
    let (path, size_bytes, mime_type) = persist_image(
        artifacts,
        request_id,
        Path::new(source),
        capture.model_image_format,
    )
    .map_err(|error| {
        BackendError::new(
            BackendErrorCode::Internal,
            format!("failed to persist the service-owned AppShot artifact: {error}"),
        )
    })?;
    let artifact_guard = PersistedArtifactGuard::new(path.clone());
    let content_id = path
        .file_stem()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| request_id.to_string());
    let sha256 = sha256_file(&path).map_err(|error| {
        BackendError::new(
            BackendErrorCode::Internal,
            format!("failed to hash the service-owned AppShot artifact: {error}"),
        )
    })?;
    let expires_at_ms = SystemTime::now()
        .checked_add(APPSHOT_TTL)
        .and_then(|value| value.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|value| value.as_millis() as u64);
    let image = ContentRef {
        content_id,
        device_id: None,
        link_epoch: None,
        mime_type: mime_type.to_string(),
        filename: Some(
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        ),
        size_bytes,
        sha256,
        source: ContentSource::HostPrivateArtifact,
        expires_at_ms,
        persistence: ContentPersistence::Temporary,
    };
    let focused = snapshot.focused_app.as_ref();
    let focused_is_target = focused.is_some_and(|app| {
        window.pid.is_some() && window.pid == app.pid
            || window.app_id.as_deref() == Some(app.app_id.as_str())
            || window.title.is_some() && window.title.as_deref() == app.window_title.as_deref()
    });
    let app_id = window
        .app_id
        .clone()
        .or_else(|| window.wm_class.clone())
        .or_else(|| {
            focused
                .filter(|_| focused_is_target)
                .map(|app| app.app_id.clone())
        })
        .unwrap_or_else(|| "unknown".to_string());
    let bounds = capture
        .logical_rect
        .clone()
        .or_else(|| window.bounds.clone())
        .ok_or_else(|| {
            BackendError::new(
                BackendErrorCode::Internal,
                "desktop AppShot capture did not report exact window bounds",
            )
        })?;
    let semantic_projection = serde_json::json!({
        "elements": snapshot.elements,
        "focused_app": focused.filter(|_| focused_is_target),
        "accessibility": ax_status,
    });
    let semantics_complete = *ax_status != AppShotAccessibilityStatus::Unavailable
        && semantics_complete(&snapshot.diagnostics);
    let mut diagnostics = snapshot.diagnostics.clone();
    if !observation.as_ref().is_some_and(is_verified) {
        diagnostics.push(sky_cua_platform::model::DiagnosticEntry {
            code: "DesktopCaptureFenceUnavailable".to_string(),
            message: "Screenshot and accessibility semantics were sampled separately; stability was not claimed without a target-generation fence.".to_string(),
            details: None,
        });
    }
    if app_id == "unknown" {
        diagnostics.push(sky_cua_platform::model::DiagnosticEntry {
            code: "DesktopSubjectIdentityIncomplete".to_string(),
            message: "The exact window had no application identifier; using unknown.".to_string(),
            details: None,
        });
    }
    let envelope = AppShotEnvelope {
        appshot_id: request_id.to_string(),
        trigger: AppShotTrigger::Observe,
        captured_at: Utc::now(),
        consistency: desktop_consistency(&snapshot.diagnostics, observation.as_ref()),
        capture: AppShotCapture::Desktop {
            app_id,
            window_id: window.window_id.clone(),
            title: window.title.clone(),
            bounds,
            semantic_projection,
        },
        image,
        action_snapshot: AppShotActionSnapshot {
            snapshot_id: snapshot.snapshot_id.clone(),
            session_id: None,
            subject_generation: None,
        },
        coverage: AppShotCoverage {
            pixels_complete: true,
            semantics_complete,
            secure_regions_redacted: false,
            projection_truncated: false,
            total_semantic_nodes: Some(snapshot.elements.len() as u64),
            projected_semantic_nodes: Some(snapshot.elements.len() as u64),
        },
        capability_profile_id: format!(
            "desktop:{:?}:{:?}",
            snapshot.environment.semantic_backend, capture.backend
        ),
        observation,
        diagnostics,
    };
    Ok((envelope, artifact_guard))
}

pub(super) struct CaptureArtifactGuard {
    root: PathBuf,
    paths: Vec<PathBuf>,
}

impl CaptureArtifactGuard {
    fn new(env: &Env) -> Self {
        Self {
            root: capture_artifacts_dir_with_env(env),
            paths: Vec::new(),
        }
    }

    fn track(&mut self, snapshot: &AppStateSnapshot) {
        let Some(capture) = &snapshot.capture else {
            return;
        };
        for path in [&capture.screenshot_path, &capture.original_screenshot_path]
            .into_iter()
            .flatten()
        {
            let path = PathBuf::from(path);
            if path.parent() == Some(&self.root) && !self.paths.contains(&path) {
                self.paths.push(path);
            }
        }
    }
}

impl Drop for CaptureArtifactGuard {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = fs::remove_file(path);
        }
    }
}

struct PersistedArtifactGuard {
    path: PathBuf,
    published: bool,
}

impl PersistedArtifactGuard {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            published: false,
        }
    }

    fn disarm(&mut self) {
        self.published = true;
    }
}

impl Drop for PersistedArtifactGuard {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let bytes = fs::read(path)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn is_verified(status: &ObservationStatus) -> bool {
    status.confidence == ObservationConfidence::Verified
}

fn desktop_consistency(
    diagnostics: &[sky_cua_platform::model::DiagnosticEntry],
    observation: Option<&ObservationStatus>,
) -> AppShotConsistency {
    if observation.is_some_and(|status| torn(&status.causes).is_some())
        || diagnostics.iter().any(|diagnostic| {
            matches!(
                diagnostic.code.as_str(),
                "DesktopTargetChangedDuringCapture" | "CaptureChangedDuringCapture"
            )
        })
    {
        AppShotConsistency::ChangedDuringCapture
    } else if observation.is_some_and(is_verified) {
        AppShotConsistency::Stable
    } else {
        // Pixels and semantics are independently sampled until a target
        // generation fence is available; never claim a false Stable frame.
        AppShotConsistency::Partial
    }
}

fn appshot_ax_status(
    include_ax_text: bool,
    ax_read_succeeded: bool,
    semantic_backend: SemanticBackendKind,
    has_text: bool,
) -> AppShotAccessibilityStatus {
    if !include_ax_text || !ax_read_succeeded || semantic_backend == SemanticBackendKind::None {
        AppShotAccessibilityStatus::Unavailable
    } else if has_text {
        AppShotAccessibilityStatus::Available
    } else {
        AppShotAccessibilityStatus::Empty
    }
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use sky_cua_platform::model::ElementTextReadback;

    use super::*;

    #[test]
    fn request_ids_are_safe_path_components() {
        assert!(validate_request_id("req_01.good").is_ok());
        for invalid in ["", ".hidden", "../escape", "has space", "💥"] {
            assert!(validate_request_id(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn ax_text_collects_distinct_visible_readbacks() {
        let element = ElementNode {
            element_index: 0,
            parent_index: None,
            role: "label".to_string(),
            name: Some("Heading".to_string()),
            description: None,
            value: Some("Value".to_string()),
            text: Some(ElementTextReadback {
                character_count: 4,
                caret_offset: None,
                content: Some("Body".to_string()),
                content_suppressed: false,
                truncated: false,
                selections: Vec::new(),
            }),
            numeric_value: None,
            supports_editable_text: false,
            state_flags: Vec::new(),
            semantic_actions: Vec::new(),
            bounds: None,
            backend_ref: None,
        };
        assert_eq!(ax_text(&[element]).as_deref(), Some("Heading\tValue\tBody"));
    }

    #[test]
    fn ax_text_never_exceeds_its_utf8_byte_budget() {
        let element = ElementNode {
            element_index: 0,
            parent_index: None,
            role: "label".to_string(),
            name: Some(format!("{}é", "x".repeat(MAX_AX_TEXT_BYTES + 10))),
            description: None,
            value: None,
            text: None,
            numeric_value: None,
            supports_editable_text: false,
            state_flags: Vec::new(),
            semantic_actions: Vec::new(),
            bounds: None,
            backend_ref: None,
        };
        let text = ax_text(&[element]).expect("oversized text is truncated");
        assert_eq!(text.len(), MAX_AX_TEXT_BYTES);
        assert!(text.is_char_boundary(text.len()));
    }

    #[test]
    fn ax_status_distinguishes_failure_empty_and_available() {
        assert_eq!(
            appshot_ax_status(true, false, SemanticBackendKind::Atspi, false),
            AppShotAccessibilityStatus::Unavailable
        );
        assert_eq!(
            appshot_ax_status(true, true, SemanticBackendKind::Atspi, false),
            AppShotAccessibilityStatus::Empty
        );
        assert_eq!(
            appshot_ax_status(true, true, SemanticBackendKind::Atspi, true),
            AppShotAccessibilityStatus::Available
        );
        assert_eq!(
            appshot_ax_status(true, true, SemanticBackendKind::None, true),
            AppShotAccessibilityStatus::Unavailable
        );
    }

    #[test]
    fn private_appshot_artifacts_use_one_hour_leases() {
        let dir = std::env::temp_dir().join(sky_cua_platform::new_snapshot_id());
        fs::create_dir(&dir).unwrap();
        let image = dir.join("fixture.webp");
        fs::write(&image, "private").unwrap();
        let modified = image.metadata().unwrap().modified().unwrap();
        cleanup_expired(&dir, modified + Duration::from_secs(3599));
        assert!(image.exists());
        cleanup_expired(&dir, modified + Duration::from_secs(3600));
        assert!(!image.exists());
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn artifact_hash_is_sha256_of_persisted_bytes() {
        let path = std::env::temp_dir().join(format!(
            "sky-cua-appshot-hash-{}-{}",
            std::process::id(),
            sky_cua_platform::snapshot::new_snapshot_id()
        ));
        let mut file = fs::File::create(&path).expect("create hash fixture");
        file.write_all(b"desktop-appshot")
            .expect("write hash fixture");
        drop(file);
        assert_eq!(
            sha256_file(&path).expect("hash fixture"),
            "e4455bd410dd0aab5284249451579d1f28052dc0fdec4e82521d27a7753ee097"
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn consistency_never_claims_stable_without_a_target_fence() {
        assert_eq!(desktop_consistency(&[], None), AppShotConsistency::Partial);
        let changed = vec![sky_cua_platform::model::DiagnosticEntry {
            code: "DesktopTargetChangedDuringCapture".to_string(),
            message: "simulated target change".to_string(),
            details: None,
        }];
        assert_eq!(
            desktop_consistency(&changed, None),
            AppShotConsistency::ChangedDuringCapture
        );
    }

    #[test]
    fn reused_request_ids_get_distinct_artifacts() {
        let dir = std::env::temp_dir().join(format!(
            "sky-cua-appshot-{}-{}",
            std::process::id(),
            sky_cua_platform::snapshot::new_snapshot_id()
        ));
        fs::create_dir_all(&dir).expect("create source directory");
        let source = dir.join("source");
        fs::write(&source, b"same request, new content ref").expect("write source fixture");
        let persist = || persist_image(&dir.join("artifacts"), "reused-request", &source, None);
        let first = persist().expect("first artifact");
        let second = persist().expect("second artifact");
        assert_ne!(first.0, second.0);
        assert_eq!(
            fs::read(&first.0).expect("first remains"),
            b"same request, new content ref"
        );
        let _ = fs::remove_dir_all(dir);
    }
}
