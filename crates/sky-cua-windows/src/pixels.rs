use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};

/// GetDIBits returns top-down, 32-bit BGR pixels with an unused fourth byte.
pub(crate) fn dib_to_rgb(
    pixels: &[u8],
    width: u32,
    height: u32,
) -> Result<image::RgbImage, BackendError> {
    let (pixels, _) = pixels.as_chunks::<4>();
    let mut rgb = Vec::with_capacity(pixels.len() * 3);
    for &[blue, green, red, _] in pixels {
        rgb.extend_from_slice(&[red, green, blue]);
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
}
