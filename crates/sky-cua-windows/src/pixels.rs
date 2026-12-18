use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};

/// GetDIBits returns top-down, 32-bit BGR pixels with an unused fourth byte.
pub(crate) fn dib_to_rgb(
    pixels: &[u8],
    width: u32,
    height: u32,
) -> Result<image::RgbImage, BackendError> {
    let row_pitch = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(4))
        .ok_or_else(|| {
            BackendError::new(
                BackendErrorCode::Internal,
                "Windows screenshot width overflowed row pitch calculation",
            )
        })?;
    let expected_len = usize::try_from(height)
        .ok()
        .and_then(|h| h.checked_mul(row_pitch))
        .ok_or_else(|| {
            BackendError::new(
                BackendErrorCode::Internal,
                "Windows screenshot dimensions overflowed buffer size",
            )
        })?;
    if pixels.len() != expected_len {
        return Err(BackendError::new(
            BackendErrorCode::Internal,
            format!(
                "Windows screenshot buffer length mismatch: got {} bytes, expected {expected_len}",
                pixels.len()
            ),
        ));
    }
    bgra_strided_to_rgb(pixels, width, height, row_pitch)
}

/// Convert top-down 32-bit BGRA pixels (with arbitrary byte row pitch, as returned by
/// D3D11 staging textures or tightly packed DIBs) into a tightly packed RGB image.
pub(crate) fn bgra_strided_to_rgb(
    pixels: &[u8],
    width: u32,
    height: u32,
    row_pitch: usize,
) -> Result<image::RgbImage, BackendError> {
    if width == 0 || height == 0 {
        return Err(BackendError::new(
            BackendErrorCode::Internal,
            format!("Windows screenshot dimensions must be non-zero: {width}x{height}"),
        ));
    }

    let width_usize = usize::try_from(width).map_err(|_| {
        BackendError::new(
            BackendErrorCode::Internal,
            "Windows screenshot width overflowed usize",
        )
    })?;
    let height_usize = usize::try_from(height).map_err(|_| {
        BackendError::new(
            BackendErrorCode::Internal,
            "Windows screenshot height overflowed usize",
        )
    })?;
    let row_bytes = width_usize.checked_mul(4).ok_or_else(|| {
        BackendError::new(
            BackendErrorCode::Internal,
            "Windows screenshot row width overflowed byte length",
        )
    })?;
    if row_pitch < row_bytes {
        return Err(BackendError::new(
            BackendErrorCode::Internal,
            format!(
                "Windows screenshot row pitch ({row_pitch}) is smaller than row byte width ({row_bytes})"
            ),
        ));
    }

    let required_len = (height_usize - 1)
        .checked_mul(row_pitch)
        .and_then(|offset| offset.checked_add(row_bytes))
        .ok_or_else(|| {
            BackendError::new(
                BackendErrorCode::Internal,
                "Windows screenshot strided buffer length overflowed",
            )
        })?;
    if pixels.len() < required_len {
        return Err(BackendError::new(
            BackendErrorCode::Internal,
            format!(
                "Windows screenshot buffer too small: got {} bytes, need at least {required_len}",
                pixels.len()
            ),
        ));
    }

    let rgb_len = width_usize
        .checked_mul(height_usize)
        .and_then(|count| count.checked_mul(3))
        .ok_or_else(|| {
            BackendError::new(
                BackendErrorCode::Internal,
                "Windows screenshot RGB buffer length overflowed",
            )
        })?;
    let mut rgb = Vec::with_capacity(rgb_len);
    for row in 0..height_usize {
        let start = row * row_pitch;
        let row_slice = &pixels[start..start + row_bytes];
        let (chunks, _) = row_slice.as_chunks::<4>();
        for &[blue, green, red, _] in chunks {
            rgb.extend_from_slice(&[red, green, blue]);
        }
    }

    image::RgbImage::from_raw(width, height, rgb).ok_or_else(|| {
        BackendError::new(
            BackendErrorCode::Internal,
            "failed to build image buffer from Windows screenshot bytes",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_capture_parity_for_a_synthetic_gdi_frame() {
        let dir = std::env::temp_dir().join(sky_cua_platform::new_snapshot_id());
        std::fs::create_dir(&dir).unwrap();
        let raw = dir.join("source.png");
        let rgb = image::RgbImage::from_fn(1600, 100, |x, y| {
            image::Rgb([x as u8, y as u8, (x ^ y) as u8])
        });
        rgb.save(&raw).unwrap();
        let expected = sky_cua_capture::prepare_model_capture(&dir, "reference", &raw).unwrap();
        let dib: Vec<u8> = rgb.pixels().flat_map(|p| [p[2], p[1], p[0], 0]).collect();
        let pixels = dib_to_rgb(&dib, 1600, 100).unwrap();
        assert_eq!(pixels, rgb);
        let model = sky_cua_capture::prepare_model_capture_from_image(
            &dir,
            "model",
            pixels.into(),
            Some(&raw),
            None,
        )
        .unwrap();
        assert_eq!(model.pixel_size, expected.pixel_size);
        assert_eq!(model.original_pixel_size, expected.original_pixel_size);
        assert_eq!(model.original_path, Some(raw));
        assert_eq!(
            std::fs::read(model.path).unwrap(),
            std::fs::read(expected.path).unwrap()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn converts_padded_bgra_stride_to_tightly_packed_rgb() {
        let row_pitch = 16;
        let mut strided = vec![0xEEu8; row_pitch * 2];
        strided[0..8].copy_from_slice(&[30, 20, 10, 255, 60, 50, 40, 255]);
        strided[row_pitch..row_pitch + 8].copy_from_slice(&[90, 80, 70, 255, 120, 110, 100, 255]);

        let rgb = bgra_strided_to_rgb(&strided, 2, 2, row_pitch).unwrap();
        assert_eq!(
            rgb.as_raw(),
            &[10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120]
        );
    }

    #[test]
    fn rejects_invalid_strided_bgra_inputs() {
        assert!(bgra_strided_to_rgb(&[0; 16], 0, 2, 8).is_err());
        assert!(bgra_strided_to_rgb(&[0; 16], 2, 0, 8).is_err());
        assert!(bgra_strided_to_rgb(&[0; 16], 2, 2, 4).is_err());
        assert!(bgra_strided_to_rgb(&[0; 12], 2, 2, 8).is_err());
        assert!(dib_to_rgb(&[0; 12], 2, 2).is_err());
    }
}
