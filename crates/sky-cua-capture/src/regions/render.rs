//! BGRA to RGB at the scale of the whole source.
//!
//! Each output pixel averages the source area it covers, using positions in
//! the complete image. A patch therefore holds exactly the same pixels as the
//! same area of a full render. A resampler that starts again at the edge of
//! every crop cannot promise that.

use image::RgbImage;

use super::{Area, Rows};

/// Source samples under one output pixel and the weight of each.
fn spans(source: u32, whole: u32, start: u32, length: u32) -> Vec<(usize, Vec<f32>)> {
    let step = f64::from(source) / f64::from(whole);
    (start..start + length)
        .map(|at| {
            let from = f64::from(at) * step;
            let to = (f64::from(at + 1) * step).min(f64::from(source));
            let first = from as usize;
            let weights = (first..to.ceil() as usize)
                .map(|i| ((to.min(i as f64 + 1.0) - from.max(i as f64)) / (to - from)) as f32)
                .collect();
            (first, weights)
        })
        .collect()
}

pub(super) fn area(
    rows: &impl Rows,
    size: (u32, u32),
    whole: (u32, u32),
    area: Area,
) -> Option<RgbImage> {
    let mut rgb = RgbImage::new(area.width, area.height);
    let out_bytes = area.width as usize * 3;
    let row = |y| {
        rows.row(y)
            .filter(|row| row.len() == size.0 as usize * 4 && y < size.1 as usize)
    };
    if size == whole {
        let start = area.x as usize * 4;
        for (y, out) in (area.y..).zip(rgb.chunks_exact_mut(out_bytes)) {
            let row = &row(y as usize)?[start..start + area.width as usize * 4];
            for (out, [b, g, r, _]) in out.as_chunks_mut::<3>().0.iter_mut().zip(row.as_chunks().0)
            {
                *out = [*r, *g, *b];
            }
        }
        return Some(rgb);
    }

    let across = spans(size.0, whole.0, area.x, area.width);
    let down = spans(size.1, whole.1, area.y, area.height);
    let first = across.first()?.0;
    let (last, weights) = across.last()?;
    let source = first * 4..(last + weights.len()) * 4;
    let mut sums = vec![0.0_f32; source.len()];
    for ((top, weights), out) in down.iter().zip(rgb.chunks_exact_mut(out_bytes)) {
        sums.fill(0.0);
        for (y, weight) in (*top..).zip(weights) {
            let row = &row(y)?[source.clone()];
            for (sum, value) in sums.iter_mut().zip(row) {
                *sum += weight * f32::from(*value);
            }
        }
        let sums = sums.as_chunks::<4>().0;
        for ((left, weights), out) in across.iter().zip(out.as_chunks_mut::<3>().0) {
            let mut total = [0.0_f32; 3];
            for (weight, [b, g, r, _]) in weights.iter().zip(&sums[left - first..]) {
                total[0] += weight * r;
                total[1] += weight * g;
                total[2] += weight * b;
            }
            *out = total.map(|value| (value + 0.5) as u8);
        }
    }
    Some(rgb)
}
