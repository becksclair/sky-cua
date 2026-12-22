use super::fixture::{Frame, Scene, read_mark, target_visible};
use super::*;

type Screens = [((u32, u32), u32); 3];
/// One and two pixels per point, and a size that ends in partial tiles and
/// needs uneven scaling.
const SCREENS: Screens = [((1440, 900), 1), ((1440, 900), 2), ((1531, 947), 1)];

fn limits() -> Limits {
    Limits {
        bounds: (1440, 900),
        format: ModelScreenshotFormat::Webp,
        quality: 85,
        max_bytes: MAX_ENCODED_BYTES,
    }
}

/// The same layout in a quarter of the pixels, for tests that compare with the
/// slow reference. The bounds keep the same scaling cases.
fn small() -> (Screens, Limits) {
    let limits = Limits {
        bounds: (720, 450),
        ..limits()
    };
    ([((720, 450), 1), ((720, 450), 2), ((765, 473), 1)], limits)
}

fn step(regions: &mut Regions, source: Source, frame: &impl Rows, request: Request) -> Update {
    let draft = regions.prepare(source, frame, request).unwrap();
    regions.publish(draft.encode(|| true).unwrap())
}

/// Written from the definition, without the production spans or scale path.
fn reference(frame: &Frame, whole: (u32, u32)) -> RgbImage {
    let mut raw = vec![0_u8; whole.0 as usize * whole.1 as usize * 3];
    if frame.width == whole.0 && frame.height == whole.1 {
        for y in 0..whole.1 as usize {
            let src = frame.row(y).unwrap();
            let dst = &mut raw[y * whole.0 as usize * 3..(y + 1) * whole.0 as usize * 3];
            for (dst_px, src_px) in dst
                .as_chunks_mut::<3>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<4>().0)
            {
                dst_px[0] = src_px[2];
                dst_px[1] = src_px[1];
                dst_px[2] = src_px[0];
            }
        }
        return RgbImage::from_raw(whole.0, whole.1, raw).unwrap();
    }

    let build_spans = |from: u32, to: u32| -> (Vec<(usize, std::ops::Range<usize>)>, Vec<f64>) {
        let step = f64::from(from) / f64::from(to);
        let mut spans = Vec::with_capacity(to as usize);
        let mut weights = Vec::with_capacity(to as usize * 3);
        for at in 0..to {
            let start = f64::from(at) * step;
            let end = f64::from(at + 1) * step;
            let first = start as u32;
            let last = (end.ceil() as u32).min(from);
            let weight_start = weights.len();
            for src in first..last {
                weights.push(end.min(f64::from(src) + 1.0) - start.max(f64::from(src)));
            }
            spans.push((first as usize, weight_start..weights.len()));
        }
        (spans, weights)
    };

    let (x_spans, x_weights) = build_spans(frame.width, whole.0);
    let (y_spans, y_weights) = build_spans(frame.height, whole.1);
    let row_bytes = whole.0 as usize * 3;
    let mut src_rows: Vec<&[u8]> = Vec::new();

    for (y, (sy_start, y_range)) in y_spans.iter().enumerate() {
        let wy_slice = &y_weights[y_range.clone()];
        src_rows.clear();
        for sy in *sy_start..(*sy_start + wy_slice.len()) {
            src_rows.push(frame.row(sy).unwrap());
        }
        let dst_row = &mut raw[y * row_bytes..(y + 1) * row_bytes];
        for (dst_px, (sx_start, x_range)) in dst_row.as_chunks_mut::<3>().0.iter_mut().zip(&x_spans)
        {
            let wx_slice = &x_weights[x_range.clone()];
            let sx_byte_start = *sx_start * 4;
            let mut r = 0.0;
            let mut g = 0.0;
            let mut b = 0.0;
            let mut total = 0.0;
            for (&wy, row) in wy_slice.iter().zip(&src_rows) {
                let mut offset = sx_byte_start;
                for &wx in wx_slice {
                    let weight = wy * wx;
                    r += weight * f64::from(row[offset + 2]);
                    g += weight * f64::from(row[offset + 1]);
                    b += weight * f64::from(row[offset]);
                    total += weight;
                    offset += 4;
                }
            }
            dst_px[0] = (r / total).round() as u8;
            dst_px[1] = (g / total).round() as u8;
            dst_px[2] = (b / total).round() as u8;
        }
    }
    RgbImage::from_raw(whole.0, whole.1, raw).unwrap()
}

#[test]
fn reference_matches_direct_definition_exactly() {
    let direct = |frame: &Frame, whole: (u32, u32)| -> RgbImage {
        let axis = |at: u32, from: u32, to: u32| {
            let step = f64::from(from) / f64::from(to);
            (f64::from(at) * step, f64::from(at + 1) * step)
        };
        RgbImage::from_fn(whole.0, whole.1, |x, y| {
            let (left, right) = axis(x, frame.width, whole.0);
            let (top, bottom) = axis(y, frame.height, whole.1);
            let mut sum = [0.0; 3];
            let mut total = 0.0;
            for sy in top as u32..(bottom.ceil() as u32).min(frame.height) {
                let row = frame.row(sy as usize).unwrap();
                for sx in left as u32..(right.ceil() as u32).min(frame.width) {
                    let overlap = |from: f64, to: f64, at: u32| {
                        to.min(f64::from(at) + 1.0) - from.max(f64::from(at))
                    };
                    let weight = overlap(top, bottom, sy) * overlap(left, right, sx);
                    for (channel, sum) in sum.iter_mut().enumerate() {
                        *sum += weight * f64::from(row[sx as usize * 4 + 2 - channel]);
                    }
                    total += weight;
                }
            }
            image::Rgb(sum.map(|sum| (sum / total).round() as u8))
        })
    };

    for ((size, scale), whole) in [
        (((720, 450), 1), (720, 450)),
        (((720, 450), 2), (180, 113)),
        (((765, 473), 1), (191, 118)),
    ] {
        let frame = Scene::new(size, scale).draw();
        assert_eq!(reference(&frame, whole), direct(&frame, whole));
    }
}

fn worst(a: &RgbImage, b: &RgbImage) -> u8 {
    assert_eq!(a.dimensions(), b.dimensions());
    a.as_raw()
        .iter()
        .zip(b.as_raw())
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap()
}

pub(super) fn psnr(a: &RgbImage, b: &RgbImage) -> f64 {
    assert_eq!(a.dimensions(), b.dimensions());
    let squares: u64 = a
        .as_raw()
        .iter()
        .zip(b.as_raw())
        .map(|(a, b)| u64::from(a.abs_diff(*b)).pow(2))
        .sum();
    let mean = squares as f64 / a.as_raw().len() as f64;
    10.0 * (255.0 * 255.0 / mean.max(1e-9)).log10()
}

fn canvas_mark(canvas: &Canvas, size: (u32, u32)) -> Option<u16> {
    let pixels = canvas.pixels()?;
    let scale = f64::from(pixels.width()) / f64::from(size.0);
    read_mark(pixels, |x, y| ((x * scale) as u32, (y * scale) as u32))
}

#[test]
fn copied_patches_rebuild_the_full_frame_exactly() {
    let (screens, limits) = small();
    for (size, scale) in screens {
        let before = Scene::new(size, scale);
        let first = before.draw();
        for (name, after) in before.changes() {
            let second = after.draw();
            let mut regions = Regions::new(limits);
            let Plan::Full(full) = regions
                .prepare(first.source(1, scale), &first, Request::Composite(None))
                .unwrap()
                .plan
            else {
                panic!("the first answer must be complete");
            };
            assert!(
                worst(&full.rgb, &reference(&first, full.whole)) <= 1,
                "{name}"
            );

            let update = step(
                &mut regions,
                first.source(1, scale),
                &first,
                Request::Composite(None),
            );
            let draft = regions
                .prepare(
                    second.source(2, scale),
                    &second,
                    Request::Composite(Some(update.revision())),
                )
                .unwrap();
            let mut rebuilt = full.rgb;
            match draft.plan {
                Plan::Unchanged { parent } => {
                    assert_eq!((name, parent), ("static", update.revision()));
                }
                Plan::Patches { parent, images } => {
                    assert_eq!(parent, update.revision());
                    assert!(images.len() <= 8, "{name}");
                    for image in images {
                        assert_eq!(image.whole, full.whole);
                        image::imageops::replace(
                            &mut rebuilt,
                            &image.rgb,
                            image.area.x.into(),
                            image.area.y.into(),
                        );
                    }
                }
                Plan::Full(image) => rebuilt = image.rgb,
                _ => panic!("{name}: not a composite"),
            }
            let whole = rebuilt.dimensions();
            let expected = render::area(
                &second,
                (second.width, second.height),
                whole,
                Area::of(whole),
            )
            .unwrap();
            assert!(rebuilt == expected, "{name} at {size:?} x{scale}");
            assert!(worst(&expected, &reference(&second, whole)) <= 1, "{name}");
        }
    }
}

/// One pixel of contrast on a flat frame, so nothing nearby can hide a miss.
struct Dot {
    size: (u32, u32),
    rows: Vec<Vec<u8>>,
}

impl Dot {
    fn new(size: (u32, u32), at: Option<(u32, u32)>) -> Self {
        let mut rows = vec![vec![128; size.0 as usize * 4]; size.1 as usize];
        if let Some((x, y)) = at {
            rows[y as usize][x as usize * 4..][..3].fill(255);
        }
        Self { size, rows }
    }

    fn source(&self, sequence: u64) -> Source {
        Source {
            width: self.size.0,
            height: self.size.1,
            revision: Revision {
                generation: 1,
                sequence,
            },
            presented: Duration::from_millis(sequence * 33),
            bounds: RectF {
                x: -1800.0,
                y: -240.0,
                width: 720.0,
                height: 450.0,
                space: sky_cua_platform::model::CoordinateSpace::DesktopLogical,
            },
        }
    }
}

impl Rows for Dot {
    fn row(&self, y: usize) -> Option<&[u8]> {
        self.rows.get(y).map(Vec::as_slice)
    }
}

#[test]
fn one_pixel_at_any_tile_or_frame_edge_is_found_and_rebuilt() {
    let size = (331, 203);
    let edges = |length: u32| [0, 31, 32, 63, 64, 95, 96, 159, 160, 192, length - 1];
    for bounds in [size, (211, 131), (97, 200)] {
        let limits = Limits { bounds, ..limits() };
        let blank = Dot::new(size, None);
        let whole = fit(size, bounds);
        let base = render::area(&blank, size, whole, Area::of(whole)).unwrap();
        // Each probe only prepares a draft. The published baseline stays blank.
        let mut regions = Regions::new(limits);
        let held = step(
            &mut regions,
            blank.source(1),
            &blank,
            Request::Composite(None),
        )
        .revision();
        for x in edges(size.0) {
            for y in edges(size.1) {
                let dot = Dot::new(size, Some((x, y)));
                let plan = regions
                    .prepare(dot.source(2), &dot, Request::Composite(Some(held)))
                    .unwrap()
                    .plan;
                let Plan::Patches { images, .. } = plan else {
                    panic!("pixel {x},{y} was missed at {bounds:?}");
                };
                let mut rebuilt = base.clone();
                for image in images {
                    image::imageops::replace(
                        &mut rebuilt,
                        &image.rgb,
                        image.area.x.into(),
                        image.area.y.into(),
                    );
                }
                let expected = render::area(&dot, size, whole, Area::of(whole)).unwrap();
                assert!(rebuilt == expected, "pixel {x},{y} at {bounds:?}");
            }
        }
    }
}

#[test]
fn decoded_updates_match_a_fresh_full_image_on_a_scaled_screen() {
    decoded_updates_match_a_fresh_full_image(1);
}

#[test]
fn decoded_updates_match_a_fresh_full_image_on_an_odd_sized_screen() {
    decoded_updates_match_a_fresh_full_image(2);
}

/// Runs a whole session. Each screen is a test of its own so that they run in parallel.
fn decoded_updates_match_a_fresh_full_image(screen: usize) {
    let (screens, limits) = small();
    let (size, scale) = screens[screen];
    let mut regions = Regions::new(limits);
    let mut canvas = Canvas::default();
    let mut scene = Scene::new(size, scale);
    let mut kinds = [0; 3];
    for sequence in 1..=18_u64 {
        scene.tick = scene.tick.wrapping_add(263);
        scene = scene.changes()[sequence as usize % 9].1;
        scene.tick ^= sequence as u16;
        let frame = scene.draw();
        let update = step(
            &mut regions,
            frame.source(sequence, scale),
            &frame,
            Request::Composite(canvas.held()),
        );
        kinds[match update.body {
            Body::Full(_) => 0,
            Body::Patches { .. } => 1,
            _ => 2,
        }] += 1;
        canvas.apply(&update).unwrap();
        assert_eq!(canvas.held(), Some(update.source.revision));
        assert_eq!(canvas_mark(&canvas, size), Some(scene.tick));

        let mut fresh = Canvas::default();
        fresh
            .apply(&step(
                &mut Regions::new(limits),
                frame.source(sequence, scale),
                &frame,
                Request::Composite(None),
            ))
            .unwrap();
        // Every pixel was encoded once from the source, so loss cannot build up.
        let pixels = canvas.pixels().unwrap();
        let truth = reference(&frame, pixels.dimensions());
        let (patched, full) = (psnr(pixels, &truth), psnr(fresh.pixels().unwrap(), &truth));
        assert!(
            patched > full - 1.0,
            "step {sequence}: {patched:.2} dB against {full:.2} dB"
        );
    }
    assert!(kinds[0] >= 1 && kinds[1] >= 8, "{kinds:?}");
}

#[test]
fn an_unchanged_frame_keeps_the_revision_and_reports_when_it_was_seen() {
    let frame = Scene::new((1440, 900), 1).draw();
    let mut regions = Regions::new(limits());
    let first = step(
        &mut regions,
        frame.source(1, 1),
        &frame,
        Request::Composite(None),
    );
    // Different padding, the same visible pixels.
    let again = Scene::new((1440, 900), 1).draw();
    for request in [
        Request::Composite(Some(first.revision())),
        Request::Standalone(Some(first.revision())),
        Request::Thumbnail(Some(first.revision())),
    ] {
        let update = step(&mut regions, again.source(5, 1), &again, request);
        assert_eq!(
            update.body,
            Body::Unchanged {
                parent: first.revision()
            }
        );
        assert_eq!(update.revision(), first.revision());
        assert_eq!(update.source.presented, Duration::from_millis(165));
        assert_eq!(update.encoded_bytes(), 0);
    }
    // The producer may offer the same idle frame twice.
    struct Unread;
    impl Rows for Unread {
        fn row(&self, _: usize) -> Option<&[u8]> {
            panic!("a repeated revision needs no pixels")
        }
    }
    let idle = regions
        .prepare(
            first.source.clone(),
            &Unread,
            Request::Composite(Some(first.revision())),
        )
        .unwrap();
    assert_eq!(idle.copied_bytes(), 0);
}

#[test]
fn a_lost_update_is_detected_and_never_blended() {
    let scene = Scene::new((1440, 900), 1);
    let frames = [
        scene,
        Scene { word: 2, ..scene },
        Scene {
            word: 2,
            digit: 8,
            tick: 7,
            ..scene
        },
    ]
    .map(Scene::draw);
    let mut regions = Regions::new(limits());
    let mut canvas = Canvas::default();
    let first = step(
        &mut regions,
        frames[0].source(1, 1),
        &frames[0],
        Request::Composite(None),
    );
    canvas.apply(&first).unwrap();
    let lost = step(
        &mut regions,
        frames[1].source(2, 1),
        &frames[1],
        Request::Composite(canvas.held()),
    );

    // The consumer still names revision 1, so the answer covers both changes.
    let recovered = step(
        &mut regions,
        frames[2].source(3, 1),
        &frames[2],
        Request::Composite(canvas.held()),
    );
    let Body::Patches { parent, .. } = &recovered.body else {
        panic!("{recovered:?}");
    };
    assert_eq!(*parent, first.revision());
    let mut direct = Canvas::default();
    direct.apply(&first).unwrap();
    direct.apply(&recovered).unwrap();
    let truth = reference(&frames[2], (1440, 900));
    assert!(psnr(direct.pixels().unwrap(), &truth) > 30.0);
    assert_eq!(canvas_mark(&direct, (1440, 900)), Some(7));

    // A producer that assumed delivery would send this instead.
    let mut assumed = Regions::new(limits());
    step(
        &mut assumed,
        frames[1].source(2, 1),
        &frames[1],
        Request::Composite(None),
    );
    let gap = step(
        &mut assumed,
        frames[2].source(3, 1),
        &frames[2],
        Request::Composite(Some(lost.revision())),
    );
    assert_eq!(canvas.apply(&gap), Err(Mismatch::Parent));
    assert!(canvas.pixels().is_none() && canvas.held().is_none());
    let reset = step(
        &mut assumed,
        frames[2].source(4, 1),
        &frames[2],
        Request::Composite(canvas.held()),
    );
    assert!(matches!(reset.body, Body::Full(_)));
    canvas.apply(&reset).unwrap();
    assert_eq!(canvas_mark(&canvas, (1440, 900)), Some(7));
    assert_eq!(canvas.apply(&gap), Err(Mismatch::Stale));
    assert_eq!(canvas.held(), Some(reset.revision()));
}

#[test]
fn the_reference_check_notices_a_missing_patch() {
    let before = Scene::new((1440, 900), 1);
    let after = Scene {
        sparse: true,
        tick: 99,
        ..before
    };
    let (first, second) = (before.draw(), after.draw());
    let mut regions = Regions::new(limits());
    let mut canvas = Canvas::default();
    let full = step(
        &mut regions,
        first.source(1, 1),
        &first,
        Request::Composite(None),
    );
    canvas.apply(&full).unwrap();
    let mut update = step(
        &mut regions,
        second.source(2, 1),
        &second,
        Request::Composite(canvas.held()),
    );
    let Body::Patches { images, .. } = &mut update.body else {
        panic!("{update:?}");
    };
    let mark = images
        .iter()
        .position(|image| image.area.x <= 280 && image.area.right() >= 376)
        .unwrap();
    images.remove(mark);
    canvas.apply(&update).unwrap();
    assert_eq!(
        canvas_mark(&canvas, (1440, 900)),
        Some(0xC0DE),
        "stale mark"
    );
    let truth = reference(&second, (1440, 900));
    assert!(worst(canvas.pixels().unwrap(), &truth) > 200);
}

#[test]
fn unknown_foreign_or_resized_bases_always_reset() {
    let scene = Scene::new((1440, 900), 1);
    let frame = scene.draw();
    let next = Scene { digit: 8, ..scene }.draw();
    let resized = Scene::new((1200, 800), 1).draw();
    let moved = {
        let mut source = next.source(2, 1);
        source.bounds.x += 10.0;
        source
    };
    let restarted = {
        let mut source = next.source(2, 1);
        source.revision.generation = 2;
        source
    };
    let held = frame.source(1, 1).revision;
    let never = Revision {
        sequence: 77,
        ..held
    };
    for (source, frame_2, base) in [
        (next.source(2, 1), &next, None),
        (next.source(2, 1), &next, Some(never)),
        (restarted, &next, Some(held)),
        (moved, &next, Some(held)),
        (resized.source(2, 1), &resized, Some(held)),
    ] {
        for request in [Request::Composite(base), Request::Standalone(base)] {
            let mut regions = Regions::new(limits());
            step(
                &mut regions,
                frame.source(1, 1),
                &frame,
                Request::Composite(None),
            );
            let update = step(&mut regions, source.clone(), frame_2, request);
            assert!(matches!(update.body, Body::Full(_)), "{update:?}");
        }
    }

    let mut regions = Regions::new(limits());
    step(
        &mut regions,
        next.source(2, 1),
        &next,
        Request::Composite(None),
    );
    let rewind = regions.prepare(
        frame.source(1, 1),
        &frame,
        Request::Composite(Some(next.source(2, 1).revision)),
    );
    assert!(matches!(rewind, Err(Fault::Stale)));
    regions.clear();
    assert_eq!(regions.retained_bytes(), 0);
}

#[test]
fn scaled_crop_stays_inside_limits() {
    // At 2x, the crop starts partway through a scaled row. Rounding
    // outward on both ends must still respect the consumer's cap.
    let size = (2880, 1800);
    let bounds = limits().bounds;
    let crop = Area {
        x: 0,
        y: 96,
        width: 640,
        height: 992,
    };
    let scaled = crop.scaled(size, fit_crop(size, crop, bounds));
    assert!(
        scaled.width <= bounds.0 && scaled.height <= bounds.1,
        "{scaled:?}"
    );
}

#[test]
fn thumbnails_respect_tighter_image_bounds() {
    let frame = Scene::new((1440, 900), 2).draw();
    let mut regions = Regions::new(Limits {
        bounds: (200, 150),
        ..limits()
    });
    let thumb = step(
        &mut regions,
        frame.source(1, 2),
        &frame,
        Request::Thumbnail(None),
    );
    let Body::Thumbnail(image) = thumb.body else {
        panic!("expected thumbnail")
    };
    assert_eq!(image.whole, (200, 125));
}

#[test]
fn unchanged_frame_rejects_late_patch() {
    let scene = Scene::new((720, 450), 1);
    let first = scene.draw();
    let other = Scene { word: 2, ..scene }.draw();
    let mut regions = Regions::new(limits());
    let mut canvas = Canvas::default();
    let initial = step(
        &mut regions,
        first.source(1, 1),
        &first,
        Request::Composite(None),
    );
    canvas.apply(&initial).unwrap();
    let request = Request::Composite(canvas.held());
    let delayed = step(&mut regions, other.source(3, 1), &other, request);
    assert!(matches!(delayed.body, Body::Patches { .. }));
    let latest = step(&mut regions, first.source(5, 1), &first, request);
    assert!(matches!(latest.body, Body::Unchanged { .. }));
    canvas.apply(&latest).unwrap();
    assert_eq!(canvas.held(), Some(initial.revision()));
    assert_eq!(canvas.apply(&delayed), Err(Mismatch::Stale));
    assert_eq!(canvas.held(), Some(initial.revision()));
}

#[test]
fn a_crop_keeps_small_changes_readable_at_their_desktop_position() {
    for (size, scale) in SCREENS {
        let before = Scene::new(size, scale);
        let first = before.draw();
        for (name, after) in before.changes() {
            let second = after.draw();
            let mut regions = Regions::new(limits());
            let seen = step(
                &mut regions,
                first.source(1, scale),
                &first,
                Request::Standalone(None),
            );
            let update = step(
                &mut regions,
                second.source(2, scale),
                &second,
                Request::Standalone(Some(seen.revision())),
            );
            let Body::Crop { parent, image } = &update.body else {
                assert!(
                    matches!(name, "static" | "scroll" | "sparse"),
                    "{name} {update:?}"
                );
                continue;
            };
            assert_eq!(*parent, seen.revision());
            let bounds = image.observed_at(&update.source);
            assert!(bounds.width >= 320.0 && bounds.height >= 240.0, "{name}");
            assert!(bounds.x >= -1800.0 && bounds.y >= -240.0);
            assert!(image.area.width <= 1440 && image.area.height <= 900);
            if name == "mark" {
                let decoded = image::load_from_memory(&image.bytes).unwrap().to_rgb8();
                assert_eq!(decoded.dimensions(), (image.area.width, image.area.height));
                let pixel = |x: f64, y: f64| {
                    (
                        ((x - 1800.0 - bounds.x) / bounds.width * f64::from(decoded.width()))
                            as u32,
                        ((y - 240.0 - bounds.y) / bounds.height * f64::from(decoded.height()))
                            as u32,
                    )
                };
                assert_eq!(
                    read_mark(&decoded, pixel),
                    Some(0xC0DE ^ 0x1234),
                    "{size:?} x{scale}"
                );
                // The detector fails when the crop is misplaced by one cell.
                assert_ne!(
                    read_mark(&decoded, |x, y| pixel(x + 12.0, y)),
                    Some(0xC0DE ^ 0x1234)
                );
                assert_eq!(
                    image.whole,
                    (size.0 * scale, size.1 * scale),
                    "native detail"
                );
            }
        }
    }
}

#[test]
fn a_thumbnail_is_bounded_and_never_becomes_a_base() {
    let scene = Scene::new((1440, 900), 2);
    let (first, second) = (scene.draw(), Scene { word: 2, ..scene }.draw());
    let mut regions = Regions::new(limits());
    let small = step(
        &mut regions,
        first.source(1, 2),
        &first,
        Request::Thumbnail(None),
    );
    let Body::Thumbnail(image) = &small.body else {
        panic!("{small:?}");
    };
    assert_eq!(image.whole, (320, 200));
    assert_eq!(image.observed_at(&small.source), small.source.bounds);
    assert_eq!(Canvas::default().apply(&small), Err(Mismatch::Standalone));
    for request in [
        Request::Composite(Some(small.revision())),
        Request::Standalone(Some(small.revision())),
    ] {
        let mut regions = Regions::new(limits());
        step(
            &mut regions,
            first.source(1, 2),
            &first,
            Request::Thumbnail(None),
        );
        let update = step(&mut regions, second.source(2, 2), &second, request);
        assert!(matches!(update.body, Body::Full(_)), "{update:?}");
    }
    let next = step(
        &mut regions,
        second.source(2, 2),
        &second,
        Request::Thumbnail(Some(small.revision())),
    );
    assert!(matches!(next.body, Body::Thumbnail(_)));
}

/// The first two frames, sent as a complete image and then as one crop.
fn read_alone(frames: &[Frame; 3]) -> (Regions, Canvas, Revision) {
    let mut regions = Regions::new(limits());
    let mut canvas = Canvas::default();
    let first = step(
        &mut regions,
        frames[0].source(1, 1),
        &frames[0],
        Request::Standalone(None),
    );
    canvas.apply(&first).unwrap();
    let crop = step(
        &mut regions,
        frames[1].source(2, 1),
        &frames[1],
        Request::Standalone(canvas.held()),
    );
    assert!(matches!(crop.body, Body::Crop { .. }), "{crop:?}");
    assert_eq!(canvas.apply(&crop), Err(Mismatch::Standalone));
    (regions, canvas, crop.revision())
}

#[test]
fn a_crop_extends_standalone_reading_of_the_same_frame() {
    a_crop_extends_standalone_reading_but_never_a_composite(2, 1);
}

#[test]
fn a_crop_extends_standalone_reading_of_an_unchanged_later_frame() {
    a_crop_extends_standalone_reading_but_never_a_composite(3, 1);
}

#[test]
fn a_crop_extends_standalone_reading_of_a_changed_later_frame() {
    a_crop_extends_standalone_reading_but_never_a_composite(3, 2);
}

/// Each later frame is a test of its own so that they run in parallel.
fn a_crop_extends_standalone_reading_but_never_a_composite(sequence: u64, frame: usize) {
    let scene = Scene::new((1440, 900), 1);
    let frames = [1, 2, 3].map(|tick| Scene { tick, ..scene }.draw());
    let source = frames[frame].source(sequence, 1);

    // The canvas never held the crop's revision, so only a reset helps.
    let (mut regions, mut canvas, crop) = read_alone(&frames);
    let request = Request::Composite(Some(crop));
    let reset = step(&mut regions, source.clone(), &frames[frame], request);
    assert!(matches!(reset.body, Body::Full(_)), "{reset:?}");
    canvas.apply(&reset).unwrap();
    assert_eq!(canvas_mark(&canvas, scene.size), Some(frame as u16 + 1));
    // From there patches work again.
    let update = step(
        &mut regions,
        frames[0].source(9, 1),
        &frames[0],
        Request::Composite(canvas.held()),
    );
    assert!(matches!(update.body, Body::Patches { .. }), "{update:?}");
    canvas.apply(&update).unwrap();
    assert_eq!(canvas_mark(&canvas, scene.size), Some(1));

    // Naming what the canvas really holds needs no reset.
    let (mut regions, mut canvas, _) = read_alone(&frames);
    let request = Request::Composite(canvas.held());
    let update = step(&mut regions, source.clone(), &frames[frame], request);
    assert!(matches!(update.body, Body::Patches { .. }), "{update:?}");
    canvas.apply(&update).unwrap();
    assert_eq!(canvas_mark(&canvas, scene.size), Some(frame as u16 + 1));

    // The reader that saw the crop continues from it.
    for request in [
        Request::Standalone(Some(crop)),
        Request::Thumbnail(Some(crop)),
    ] {
        let (mut regions, ..) = read_alone(&frames);
        let update = step(&mut regions, source.clone(), &frames[frame], request);
        match (&update.body, frame, request) {
            (Body::Unchanged { parent }, 1, _)
            | (Body::Crop { parent, .. }, 2, Request::Standalone(_)) => {
                assert_eq!(*parent, crop);
            }
            (Body::Thumbnail(_), 2, Request::Thumbnail(_)) => {}
            _ => panic!("{update:?}"),
        }
    }
}

#[test]
fn an_older_frame_never_follows_any_kind_of_newer_revision() {
    let scene = Scene::new((1440, 900), 1);
    let frames = [1, 2, 3].map(|tick| Scene { tick, ..scene }.draw());
    let moved = {
        let mut source = frames[0].source(1, 1);
        source.bounds.x += 10.0;
        source
    };
    let ended = {
        let mut source = frames[0].source(99, 1);
        source.revision.generation = 0;
        source
    };
    for source in [frames[0].source(1, 1), moved, ended] {
        for sent in [
            Request::Composite as fn(_) -> _,
            Request::Standalone,
            Request::Thumbnail,
        ] {
            for next in [
                Request::Composite as fn(_) -> _,
                Request::Standalone,
                Request::Thumbnail,
            ] {
                let mut regions = Regions::new(limits());
                let mut held = None;
                for (sequence, frame) in [(2, &frames[1]), (3, &frames[2])] {
                    let source = frame.source(sequence, 1);
                    held = Some(step(&mut regions, source, frame, sent(held)).revision());
                }
                let result = regions.prepare(source.clone(), &frames[0], next(held));
                assert!(matches!(result, Err(Fault::Stale)), "{:?}", next(held));
            }
        }
    }
}

#[test]
fn an_oversized_answer_falls_back_to_a_thumbnail_then_fails() {
    let scene = Scene::new((1440, 900), 1);
    let (first, second) = (scene.draw(), Scene { word: 2, ..scene }.draw());
    let tight = |max_bytes| Limits {
        max_bytes,
        ..limits()
    };
    let mut regions = Regions::new(tight(40_000));
    let update = step(
        &mut regions,
        first.source(1, 1),
        &first,
        Request::Composite(None),
    );
    assert!(matches!(update.body, Body::Thumbnail(_)), "{update:?}");
    assert!(update.encoded_bytes() <= 40_000);
    let retry = step(
        &mut regions,
        second.source(2, 1),
        &second,
        Request::Composite(Some(update.revision())),
    );
    assert!(matches!(retry.body, Body::Thumbnail(_)), "{retry:?}");

    let draft = Regions::new(tight(100))
        .prepare(first.source(1, 1), &first, Request::Composite(None))
        .unwrap();
    assert!(matches!(draft.encode(|| true), Err(Fault::TooLarge)));
}

#[test]
fn cancellation_publishes_nothing_and_stops_between_images() {
    let before = Scene::new((1440, 900), 1);
    let (first, second) = (
        before.draw(),
        Scene {
            sparse: true,
            ..before
        }
        .draw(),
    );
    let mut regions = Regions::new(limits());
    let seen = step(
        &mut regions,
        first.source(1, 1),
        &first,
        Request::Composite(None),
    );
    let request = Request::Composite(Some(seen.revision()));
    let draft = regions
        .prepare(second.source(2, 1), &second, request)
        .unwrap();
    assert!(draft.plan.images().len() > 2);
    let checks = std::cell::Cell::new(0);
    let result = draft.encode(|| {
        checks.set(checks.get() + 1);
        checks.get() < 3
    });
    assert!(matches!(result, Err(Fault::Cancelled)));
    assert_eq!(checks.get(), 3, "no further image may be encoded");
    // The consumer's revision still works. The cancelled one was never sent.
    let update = step(&mut regions, second.source(3, 1), &second, request);
    assert!(matches!(update.body, Body::Patches { parent, .. } if parent == seen.revision()));
}

#[test]
fn memory_stays_bounded_across_many_updates() {
    let mut regions = Regions::new(limits());
    let mut scene = Scene::new((1440, 900), 2);
    let mut held = None;
    let tiles = 2880_usize.div_ceil(32) * 1800_usize.div_ceil(32);
    for sequence in 1..=20 {
        scene.tick += 1;
        let frame = scene.draw();
        let draft = regions
            .prepare(frame.source(sequence, 2), &frame, Request::Composite(held))
            .unwrap();
        assert!(draft.copied_bytes() <= 1440 * 900 * 3);
        // Two answers in three are lost, so both tile sets stay in use.
        let update = regions.publish(draft.encode(|| true).unwrap());
        if sequence % 3 == 1 {
            held = Some(update.revision());
        }
        assert!(regions.retained_bytes() <= 2 * tiles * 8);
    }
}

#[test]
fn scattered_changes_stay_covered_and_bounded() {
    let size = (5120, 2880);
    let (columns, rows) = (160, 90);
    let before = vec![0; columns * rows];
    for pattern in 0..6_usize {
        let after = (0..columns * rows)
            .map(|i| {
                let (x, y) = (i % columns, i / columns);
                u64::from(match pattern {
                    0 => (x + y) % 2 == 0,
                    1 => x == y,
                    2 => i == 0 || i == columns * rows - 1,
                    3 => x % 20 == 0 && y % 20 == 0,
                    4 => (x * 7919 + y * 104_729) % 97 == 0,
                    _ => x == 0 || y == 0 || x == columns - 1 || y == rows - 1,
                })
            })
            .collect::<Vec<_>>();
        let areas = coalesce(size, &before, &after);
        assert!((1..=8).contains(&areas.len()), "{pattern}");
        for (i, changed) in after.iter().enumerate() {
            let (x, y) = ((i % columns) as u32 * TILE, (i / columns) as u32 * TILE);
            assert!(
                *changed == 0
                    || areas.iter().any(|a| {
                        a.x <= x && a.y <= y && a.right() >= x + TILE && a.bottom() >= y + TILE
                    }),
                "pattern {pattern} lost a tile at {x},{y}"
            );
        }
        for area in areas {
            assert!(area.right() <= size.0 && area.bottom() <= size.1);
        }
    }
}

#[test]
fn bad_frames_and_damaged_images_are_refused() {
    let frame = Scene::new((1440, 900), 1).draw();
    let mut regions = Regions::new(limits());
    for (width, height, points) in [(0, 900, 1440.0), (5000, 4000, 1440.0), (1440, 900, 0.0)] {
        let mut source = frame.source(1, 1);
        (source.width, source.height) = (width, height);
        source.bounds.width = points;
        assert!(matches!(
            regions.prepare(source, &frame, Request::Composite(None)),
            Err(Fault::Unsupported)
        ));
    }
    for (width, height) in [(1440, 901), (1439, 900)] {
        let mut source = frame.source(1, 1);
        (source.width, source.height) = (width, height);
        assert!(matches!(
            regions.prepare(source, &frame, Request::Composite(None)),
            Err(Fault::Incomplete)
        ));
    }

    let good = step(
        &mut regions,
        frame.source(1, 1),
        &frame,
        Request::Composite(None),
    );
    let damage: [fn(&mut Region); 4] = [
        |image| image.bytes = image.bytes[..image.bytes.len() / 2].into(),
        |image| image.whole.0 += 1,
        |image| {
            image.area.width -= 1;
            image.whole.0 -= 1;
        },
        |image| image.format = ModelScreenshotFormat::Jpeg,
    ];
    for damage in damage {
        let mut canvas = Canvas::default();
        canvas.apply(&good).unwrap();
        let mut bad = good.clone();
        let Body::Full(image) = &mut bad.body else {
            panic!()
        };
        damage(image);
        assert_eq!(canvas.apply(&bad), Err(Mismatch::Damaged));
        assert!(canvas.pixels().is_none());
    }
}

#[test]
fn jpeg_hosts_get_jpeg_patches() {
    let scene = Scene::new((1440, 900), 1);
    let (first, second) = (scene.draw(), Scene { tick: 5, ..scene }.draw());
    let mut regions = Regions::new(Limits {
        format: ModelScreenshotFormat::Jpeg,
        ..limits()
    });
    let mut canvas = Canvas::default();
    for (sequence, frame) in [(1, &first), (2, &second)] {
        let update = step(
            &mut regions,
            frame.source(sequence, 1),
            frame,
            Request::Composite(canvas.held()),
        );
        assert!(update.images()[0].bytes.starts_with(&[0xFF, 0xD8]));
        canvas.apply(&update).unwrap();
    }
    assert_eq!(canvas_mark(&canvas, (1440, 900)), Some(5));
}

#[test]
fn newly_revealed_random_target_rebuilds_and_crops_cleanly() {
    for scale in [1, 2] {
        let base_scene = Scene::new((1440, 900), scale);
        let base_frame = base_scene.draw();
        let mut composite_regions = Regions::new(limits());
        let mut standalone_regions = Regions::new(limits());
        let mut canvas = Canvas::default();

        let full_c = step(
            &mut composite_regions,
            base_frame.source(1, scale),
            &base_frame,
            Request::Composite(None),
        );
        canvas.apply(&full_c).unwrap();
        let full_s = step(
            &mut standalone_regions,
            base_frame.source(1, scale),
            &base_frame,
            Request::Standalone(None),
        );
        let mut held_s = Some(full_s.revision());

        for seed in 1..=5 {
            let (after, target) = base_scene.with_random_target(seed);
            let frame = after.draw();
            let seq = u64::from(seed) + 1;

            let update_c = step(
                &mut composite_regions,
                frame.source(seq, scale),
                &frame,
                Request::Composite(canvas.held()),
            );
            assert!(matches!(update_c.body, Body::Patches { .. }));
            canvas.apply(&update_c).unwrap();
            let pixels = canvas.pixels().unwrap();
            let sx = f64::from(pixels.width()) / 1440.0;
            let sy = f64::from(pixels.height()) / 900.0;
            assert!(
                target_visible(pixels, target, |x, y| ((x * sx) as u32, (y * sy) as u32)),
                "composite target missing at seed {seed} scale {scale}x"
            );

            let update_s = step(
                &mut standalone_regions,
                frame.source(seq, scale),
                &frame,
                Request::Standalone(held_s),
            );
            let Body::Crop { image, .. } = &update_s.body else {
                panic!("expected standalone crop, got {:?}", update_s.body);
            };
            let decoded = image::load_from_memory(&image.bytes).unwrap().to_rgb8();
            let csx = f64::from(image.whole.0) / 1440.0;
            let csy = f64::from(image.whole.1) / 900.0;
            assert!(
                target_visible(&decoded, target, |x, y| {
                    (
                        ((x * csx) as u32)
                            .checked_sub(image.area.x)
                            .expect("target x inside standalone crop"),
                        ((y * csy) as u32)
                            .checked_sub(image.area.y)
                            .expect("target y inside standalone crop"),
                    )
                }),
                "standalone crop target missing at seed {seed} scale {scale}x"
            );
            held_s = Some(update_s.revision());
        }
    }
}
