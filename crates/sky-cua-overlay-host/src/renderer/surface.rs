//! Host-owned RAII guard around a [`wgpu::Surface`] created from raw handles.
//!
//! The unsafe raw-handle lifetime is the host's responsibility: the host keeps
//! the Wayland display and `wl_surface` alive while the guard exists, and the
//! guard's drop ensures the wgpu surface is released before those native
//! objects. A frame acquire on another thread holds a clone of the surface
//! for the length of the acquire and hands it back with the result, so the
//! last reference is always released on the host's thread. The native window
//! must outlive any acquire that is still running: wgpu-hal's occlusion check
//! reads it, so the host releases replaced windows only while no acquire runs.
use std::sync::Arc;

use anyhow::{Context, Result, bail};

use crate::renderer::wgpu::WgpuOverlayInstance;

/// A configured (or configurable) wgpu surface plus its current config.
#[derive(Debug)]
pub struct SurfaceGuard {
    surface: Arc<::wgpu::Surface<'static>>,
    config: Option<::wgpu::SurfaceConfiguration>,
}

impl SurfaceGuard {
    /// Create a surface from raw display/window handles.
    ///
    /// # Safety
    /// The caller must guarantee that `display` and `window` raw handles remain
    /// valid for the lifetime of the returned guard.
    pub fn from_raw_handles(
        instance: &WgpuOverlayInstance,
        display: ::wgpu::rwh::RawDisplayHandle,
        window: ::wgpu::rwh::RawWindowHandle,
    ) -> Result<Self> {
        let surface = unsafe {
            instance
                .inner()
                .create_surface_unsafe(::wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(display),
                    raw_window_handle: window,
                })
        }
        .context("failed to create wgpu surface from raw handles")?;
        Ok(Self {
            surface: Arc::new(surface),
            config: None,
        })
    }

    /// Surface capabilities against the chosen adapter.
    pub fn capabilities(&self, adapter: &::wgpu::Adapter) -> ::wgpu::SurfaceCapabilities {
        self.surface.get_capabilities(adapter)
    }

    /// Configure or reconfigure the surface for the given size and adapter.
    pub fn configure(
        &mut self,
        device: &::wgpu::Device,
        adapter: &::wgpu::Adapter,
        width: u32,
        height: u32,
    ) -> ::wgpu::SurfaceConfiguration {
        let capabilities = self.capabilities(adapter);
        let format = choose_surface_format(&capabilities.formats)
            .expect("renderer initialization must reject incompatible surface formats");
        let present_mode =
            choose_present_mode(&capabilities.present_modes, PRESENT_WITHOUT_DISPLAY_SYNC);
        let alpha_mode = choose_alpha_mode(&capabilities.alpha_modes);
        let config = ::wgpu::SurfaceConfiguration {
            usage: ::wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: ::wgpu::SurfaceColorSpace::Auto,
            width,
            height,
            present_mode,
            desired_maximum_frame_latency: 1,
            alpha_mode,
            view_formats: vec![format],
        };
        self.surface.configure(device, &config);
        self.config = Some(config.clone());
        config
    }

    /// Configure only if the size changed, returning the active config.
    pub fn ensure_configured(
        &mut self,
        device: &::wgpu::Device,
        adapter: &::wgpu::Adapter,
        width: u32,
        height: u32,
    ) -> ::wgpu::SurfaceConfiguration {
        if let Some(config) = self.config.as_ref()
            && config.width == width
            && config.height == height
        {
            return config.clone();
        }
        self.configure(device, adapter, width, height)
    }

    /// Borrows the underlying wgpu surface.
    pub fn surface(&self) -> &::wgpu::Surface<'static> {
        &self.surface
    }

    /// A handle to the surface for an acquire on another thread.
    pub(crate) fn shared_surface(&self) -> Arc<::wgpu::Surface<'static>> {
        Arc::clone(&self.surface)
    }
}

/// Acquires the next frame of `surface`, or `None` when the windowing system
/// is not showing it.
///
/// Transient surface states (lost or outdated after a resize or output
/// change, a momentary timeout) are recoverable: the surface is reconfigured
/// with `config` and the acquire retried once before it fails. Bailing on the
/// first transient would let a routine, self-healing event fail the renderer
/// closed for good, because the host marks it unsupported on any error.
pub(crate) fn acquire_surface_frame(
    surface: &::wgpu::Surface<'static>,
    device: &::wgpu::Device,
    config: &::wgpu::SurfaceConfiguration,
    index: usize,
) -> Result<Option<::wgpu::SurfaceTexture>> {
    let mut attempt = 0;
    loop {
        let retry_reason = match surface.get_current_texture() {
            ::wgpu::CurrentSurfaceTexture::Success(frame)
            | ::wgpu::CurrentSurfaceTexture::Suboptimal(frame) => return Ok(Some(frame)),
            // The windowing system is not showing the surface (a window just
            // ordered in, or one covered by an opaque window such as the lock
            // screen); only the Metal backend reports it. The frame is
            // skipped, not failed: treating it as an error would fail the
            // renderer closed for good the first time its window was covered.
            ::wgpu::CurrentSurfaceTexture::Occluded => return Ok(None),
            ::wgpu::CurrentSurfaceTexture::Validation => {
                bail!("wgpu validation error while acquiring overlay frame for surface {index}")
            }
            ::wgpu::CurrentSurfaceTexture::Lost | ::wgpu::CurrentSurfaceTexture::Outdated => {
                surface.configure(device, config);
                "surface lost or outdated"
            }
            ::wgpu::CurrentSurfaceTexture::Timeout => "surface timed out",
        };
        attempt += 1;
        if attempt >= 2 {
            bail!("wgpu surface {index} frame unavailable: {retry_reason}");
        }
    }
}

pub(crate) fn choose_surface_format(
    formats: &[::wgpu::TextureFormat],
) -> Option<::wgpu::TextureFormat> {
    formats
        .iter()
        .copied()
        .find(|format| *format == ::wgpu::TextureFormat::Bgra8Unorm)
        .or_else(|| {
            formats
                .iter()
                .copied()
                .find(|format| *format == ::wgpu::TextureFormat::Rgba8Unorm)
        })
}

/// Whether a surface without `Mailbox` presents unsynchronized instead of
/// waiting for the display.
///
/// The host paces its own frames and serves its socket on the same thread, so
/// a present should never block. Metal offers no `Mailbox`, and with display
/// sync on, a drawable presented to a window the window server has only just
/// started compositing is held; once the layer's drawables are all held, the
/// next frame blocks the thread for a second (observed live on macOS 27.2,
/// about once in forty show/hide cycles). The window server composites the
/// overlay window itself, so unsynchronized presents cannot tear.
const PRESENT_WITHOUT_DISPLAY_SYNC: bool = cfg!(target_os = "macos");

fn choose_present_mode(
    present_modes: &[::wgpu::PresentMode],
    without_display_sync: bool,
) -> ::wgpu::PresentMode {
    if present_modes.contains(&::wgpu::PresentMode::Mailbox) {
        ::wgpu::PresentMode::Mailbox
    } else if without_display_sync && present_modes.contains(&::wgpu::PresentMode::Immediate) {
        ::wgpu::PresentMode::Immediate
    } else {
        ::wgpu::PresentMode::Fifo
    }
}

fn choose_alpha_mode(alpha_modes: &[::wgpu::CompositeAlphaMode]) -> ::wgpu::CompositeAlphaMode {
    if alpha_modes.contains(&::wgpu::CompositeAlphaMode::PreMultiplied) {
        ::wgpu::CompositeAlphaMode::PreMultiplied
    } else if alpha_modes.contains(&::wgpu::CompositeAlphaMode::Auto) {
        ::wgpu::CompositeAlphaMode::Auto
    } else {
        // The renderer requires transparent compositing (enforced by the init
        // gate in `WgpuOverlayRenderer`), so never fall back to `Opaque`. Pick
        // the first transparent mode the surface advertises rather than the
        // first mode overall, which could be `Opaque` and silently defeat the
        // transparency guarantee.
        alpha_modes
            .iter()
            .copied()
            .find(|mode| *mode != ::wgpu::CompositeAlphaMode::Opaque)
            .unwrap_or(::wgpu::CompositeAlphaMode::Auto)
    }
}

pub(crate) fn supports_transparent_alpha_mode(alpha_modes: &[::wgpu::CompositeAlphaMode]) -> bool {
    alpha_modes
        .iter()
        .any(|mode| *mode != ::wgpu::CompositeAlphaMode::Opaque)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_choice_prefers_non_srgb_bgra_for_premultiplied_output() {
        assert_eq!(
            choose_surface_format(&[
                ::wgpu::TextureFormat::Rgba8Unorm,
                ::wgpu::TextureFormat::Bgra8UnormSrgb,
                ::wgpu::TextureFormat::Bgra8Unorm,
                ::wgpu::TextureFormat::Rgba8UnormSrgb,
            ]),
            Some(::wgpu::TextureFormat::Bgra8Unorm)
        );
    }

    #[test]
    fn format_choice_uses_non_srgb_rgba_before_srgb_formats() {
        assert_eq!(
            choose_surface_format(&[
                ::wgpu::TextureFormat::Bgra8UnormSrgb,
                ::wgpu::TextureFormat::Rgba8Unorm,
            ]),
            Some(::wgpu::TextureFormat::Rgba8Unorm)
        );
    }

    #[test]
    fn format_choice_rejects_formats_outside_display_space_contract() {
        assert_eq!(
            choose_surface_format(&[
                ::wgpu::TextureFormat::Bgra8UnormSrgb,
                ::wgpu::TextureFormat::Rgba16Float,
                ::wgpu::TextureFormat::Rgb10a2Unorm,
            ]),
            None
        );
    }

    #[test]
    fn present_mode_prefers_mailbox() {
        for without_display_sync in [false, true] {
            assert_eq!(
                choose_present_mode(
                    &[
                        ::wgpu::PresentMode::Fifo,
                        ::wgpu::PresentMode::Immediate,
                        ::wgpu::PresentMode::Mailbox
                    ],
                    without_display_sync
                ),
                ::wgpu::PresentMode::Mailbox
            );
        }
    }

    #[test]
    fn present_mode_without_mailbox_is_immediate_only_when_asked_to_skip_display_sync() {
        let metal_modes = [::wgpu::PresentMode::Fifo, ::wgpu::PresentMode::Immediate];
        assert_eq!(
            choose_present_mode(&metal_modes, true),
            ::wgpu::PresentMode::Immediate
        );
        assert_eq!(
            choose_present_mode(&metal_modes, false),
            ::wgpu::PresentMode::Fifo
        );
        assert_eq!(
            choose_present_mode(&[::wgpu::PresentMode::Fifo], true),
            ::wgpu::PresentMode::Fifo
        );
    }

    #[test]
    fn alpha_mode_prefers_premultiplied() {
        assert_eq!(
            choose_alpha_mode(&[
                ::wgpu::CompositeAlphaMode::Opaque,
                ::wgpu::CompositeAlphaMode::PreMultiplied,
            ]),
            ::wgpu::CompositeAlphaMode::PreMultiplied
        );
    }

    #[test]
    fn alpha_mode_does_not_choose_opaque_when_transparent_modes_exist() {
        assert_ne!(
            choose_alpha_mode(&[
                ::wgpu::CompositeAlphaMode::Auto,
                ::wgpu::CompositeAlphaMode::Opaque,
            ]),
            ::wgpu::CompositeAlphaMode::Opaque
        );
    }

    #[test]
    fn alpha_mode_skips_opaque_when_only_postmultiplied_is_transparent() {
        // Neither `PreMultiplied` nor `Auto` is advertised, so selection falls
        // through to the fallback branch. It must still pick the transparent
        // mode rather than the first (opaque) entry.
        assert_eq!(
            choose_alpha_mode(&[
                ::wgpu::CompositeAlphaMode::Opaque,
                ::wgpu::CompositeAlphaMode::PostMultiplied,
            ]),
            ::wgpu::CompositeAlphaMode::PostMultiplied
        );
    }

    #[test]
    fn transparent_alpha_support_rejects_opaque_only_surfaces() {
        assert!(!supports_transparent_alpha_mode(&[
            ::wgpu::CompositeAlphaMode::Opaque
        ]));
        assert!(supports_transparent_alpha_mode(&[
            ::wgpu::CompositeAlphaMode::Opaque,
            ::wgpu::CompositeAlphaMode::PreMultiplied,
        ]));
    }
}
