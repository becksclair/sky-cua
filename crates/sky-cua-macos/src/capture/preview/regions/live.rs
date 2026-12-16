//! Changed regions from a real stream, checked against one-shot captures of
//! the same window. The fixture is `scripts/macos_qa/RegionStage.swift`.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use image::RgbImage;
use serde_json::json;
use sky_cua_platform::model::CuaCancellation;
use sky_cua_platform::process::darwin::process_generation;

use super::super::tests::{released, stage, usage};
use super::super::{Scope, sck};
use super::tests::{DIRTY, STEPS};
use super::*;
use crate::capture::pixels::cg_image_to_rgb;
use crate::{MacosDesktopBackend, windows};
use sky_cua_macos_core::clock::now;

const TILE: usize = 32;

/// Mean error of every tile against the reference.
fn tiles(pixels: &RgbImage, truth: &RgbImage) -> Vec<f64> {
    assert_eq!(pixels.dimensions(), truth.dimensions());
    let columns = (truth.width() as usize).div_ceil(TILE);
    let mut sums = vec![(0_u64, 0_u64); columns * (truth.height() as usize).div_ceil(TILE)];
    for ((x, y, a), b) in pixels.enumerate_pixels().zip(truth.pixels()) {
        let sum = &mut sums[y as usize / TILE * columns + x as usize / TILE];
        sum.0 +=
            a.0.iter()
                .zip(b.0)
                .map(|(a, b)| u64::from(a.abs_diff(b)))
                .sum::<u64>();
        sum.1 += 3;
    }
    sums.iter()
        .map(|(error, count)| *error as f64 / *count as f64)
        .collect()
}

struct Opaque(Vec<Vec<u8>>);

impl Rows for Opaque {
    fn row(&self, y: usize) -> Option<&[u8]> {
        self.0.get(y).map(Vec::as_slice)
    }
}

/// The worst tile beyond what encoding the reference itself would lose. A
/// tile that missed one caret or one word stands out. Dense text does not.
fn excess(pixels: &RgbImage, truth: &RgbImage, scope: &Scope) -> f64 {
    let rows = truth
        .rows()
        .map(|row| row.flat_map(|p| [p[2], p[1], p[0], 255]).collect())
        .collect();
    let source = Source {
        revision: Revision {
            generation: 0,
            sequence: 1,
        },
        presented: Duration::ZERO,
        width: truth.width(),
        height: truth.height(),
        bounds: scope.bounds.clone(),
    };
    let mut regions = Regions::new(Limits::model());
    let draft = regions
        .prepare(source, &Opaque(rows), Request::Composite(None))
        .unwrap();
    let mut complete = Canvas::default();
    complete
        .apply(&regions.publish(draft.encode(|| true).unwrap()))
        .unwrap();
    let lossy = tiles(complete.pixels().unwrap(), truth);
    tiles(pixels, truth)
        .iter()
        .zip(lossy)
        .map(|(error, lossy)| error - lossy)
        .fold(0.0, f64::max)
}

/// Stale content in one tile exceeds this many levels on average.
const STALE: f64 = 4.0;

fn psnr(a: &RgbImage, b: &RgbImage) -> f64 {
    let squares: u64 = a
        .as_raw()
        .iter()
        .zip(b.as_raw())
        .map(|(a, b)| u64::from(a.abs_diff(*b)).pow(2))
        .sum();
    10.0 * (255.0_f64.powi(2) * a.as_raw().len() as f64 / squares.max(1) as f64).log10()
}

/// The fixture's 24-cell mark, read at window points. `map` finds the pixel.
fn mark(image: &RgbImage, map: impl Fn(f64, f64) -> (u32, u32)) -> Option<u16> {
    let mut bits = 0_u32;
    for index in 0..24 {
        let (x, y) = map(
            f64::from(286 + index % 8 * 12),
            f64::from(46 + index / 8 * 12),
        );
        let level = image.get_pixel_checked(x, y)?[1];
        if (70..185).contains(&level) {
            return None;
        }
        bits = bits << 1 | u32::from(level >= 185);
    }
    let tick = (bits >> 8) as u16;
    ((tick >> 8) as u8 ^ tick as u8 ^ 0xa5 == bits as u8).then_some(tick)
}

fn canvas_mark(canvas: &Canvas) -> Option<u16> {
    mark(canvas.pixels()?, |x, y| (x as u32, y as u32))
}

/// File bytes this process asked the kernel to write, and its footprint.
fn resources() -> (u64, u64) {
    // SAFETY: the kernel fills this version's complete structure on success.
    unsafe {
        let mut info = std::mem::zeroed::<libc::rusage_info_v4>();
        assert_eq!(
            libc::proc_pid_rusage(
                libc::getpid(),
                libc::RUSAGE_INFO_V4,
                std::ptr::from_mut(&mut info).cast()
            ),
            0
        );
        (info.ri_logical_writes, info.ri_phys_footprint)
    }
}

fn percentiles(values: &[f64]) -> serde_json::Value {
    let mut values = values.to_vec();
    values.sort_by(f64::total_cmp);
    let at = |percent: usize| {
        values
            .get((values.len() * percent).div_ceil(100).max(1) - 1)
            .map(|value| (value * 100.0).round() / 100.0)
    };
    json!({"n": values.len(), "p50": at(50), "p95": at(95), "max": values.last()})
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

struct Reader {
    backend: MacosDesktopBackend,
    scope: Scope,
    preview: RegionPreview,
    canvas: Canvas,
    restarts: usize,
    settled: u16,
}

impl Reader {
    async fn share(backend: &MacosDesktopBackend, scope: &Scope) -> RegionPreview {
        let preview = backend
            .start_preview(scope.clone(), CuaCancellation::new())
            .await
            .unwrap();
        RegionPreview::new(preview, Limits::model())
    }

    /// The complete window from a different ScreenCaptureKit API.
    async fn reference(&self) -> RgbImage {
        let frame = sck::capture_window(self.scope.window_id, self.scope.owner.pid as i32)
            .await
            .unwrap();
        assert_eq!(frame.logical_rect, self.scope.bounds);
        cg_image_to_rgb(&frame.image).unwrap()
    }

    /// Stop the document on a mark it never showed before and follow it there.
    /// The frame with that mark also holds every earlier change.
    async fn settle(&mut self) -> u16 {
        self.settled += 1;
        let tick = self.settled;
        stage(&format!("still {tick}")).await;
        let start = Instant::now();
        let mut restarted = Instant::now();
        while canvas_mark(&self.canvas) != Some(tick) {
            assert!(start.elapsed() < Duration::from_secs(10), "never settled");
            match self
                .preview
                .next(Request::Composite(self.canvas.held()))
                .await
            {
                Ok(update) => self.canvas.apply(&update).unwrap(),
                Err(Unavailable::Preview(status)) if !status.terminal() => {}
                Err(error) => panic!("{error:?}"),
            }
            // A still window repaints nothing. Missing its last frame needs a
            // new share, which also proves the reset.
            if restarted.elapsed() > Duration::from_secs(1) {
                self.restarts += 1;
                self.preview = Self::share(&self.backend, &self.scope).await;
                restarted = Instant::now();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tick
    }

    async fn verify(&mut self, name: &str) -> serde_json::Value {
        let tick = self.settle().await;
        let truth = self.reference().await;
        let pixels = self.canvas.pixels().unwrap();
        let error = excess(pixels, &truth, &self.scope);
        let result = json!({"psnr_db": psnr(pixels, &truth), "worst_tile_excess": error});
        assert!(error < STALE, "{name}: {result}");
        assert_eq!(mark(&truth, |x, y| (x as u32, y as u32)), Some(tick));
        result
    }

    /// Follow one kind of change. With `lose`, every third update never
    /// reaches the canvas, so its frame has to come again as a change.
    async fn trace(&mut self, mode: &str, lose: bool) {
        stage(mode).await;
        let begin = (Instant::now(), usage(), resources());
        let mut kinds = BTreeMap::<&str, usize>::new();
        let mut misses = BTreeMap::<String, usize>::new();
        let [mut seen, mut delivered, mut total, mut compare, mut encode] =
            <[Vec<f64>; 5]>::default();
        let [mut bytes, mut copied, mut images] = <[Vec<f64>; 3]>::default();
        let (mut previous, mut attempts, mut repeats, mut lost) = (0, 0, 0, 0);
        let (mut missing, mut redelivered) = (false, 0);
        while seen.len() < 60 && begin.0.elapsed() < Duration::from_secs(12) {
            let start = Instant::now();
            let request = Request::Composite(self.canvas.held());
            attempts += 1;
            match self.preview.next(request).await {
                Ok(update) if update.source.revision.sequence == previous => {
                    let unchanged = matches!(update.body, Body::Unchanged { .. });
                    assert_eq!(unchanged, !missing, "{mode}: {:?}", update.body);
                    self.canvas.apply(&update).unwrap();
                    redelivered += usize::from(std::mem::take(&mut missing));
                    repeats += usize::from(unchanged);
                }
                Ok(update) => {
                    let age = ms(now().saturating_sub(update.source.presented));
                    previous = update.source.revision.sequence;
                    *kinds
                        .entry(match update.body {
                            Body::Unchanged { .. } => "unchanged",
                            Body::Patches { .. } => "patches",
                            Body::Full(_) => "full",
                            _ => "other",
                        })
                        .or_default() += 1;
                    let (steps, pixels) = *STEPS.lock().unwrap();
                    let [from, encoding, done] = steps.map(Option::unwrap);
                    delivered.push(age);
                    seen.push(age - ms(from.elapsed()));
                    total.push(ms(start.elapsed()));
                    compare.push(ms(encoding - from));
                    encode.push(ms(done - encoding));
                    bytes.push(update.encoded_bytes() as f64);
                    copied.push(pixels as f64);
                    images.push(update.images().len() as f64);
                    if lose && seen.len().is_multiple_of(3) {
                        lost += 1;
                        missing = !matches!(update.body, Body::Unchanged { .. });
                    } else {
                        self.canvas.apply(&update).unwrap();
                        missing = false;
                        assert!(canvas_mark(&self.canvas).is_some(), "torn mark");
                    }
                    assert!(self.preview.retained_bytes() <= 2 * 45 * 29 * 8);
                }
                Err(error @ Unavailable::Region(_)) => panic!("{error:?}"),
                Err(Unavailable::Preview(status)) => {
                    assert!(!status.terminal(), "{mode}: {status:?}");
                    *misses.entry(format!("{status:?}")).or_default() += 1;
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (elapsed, after, held) = (begin.0.elapsed(), usage(), resources());
        let expected = json!({"mode": mode, "lost": lost});
        let reference = self.verify(&expected.to_string()).await;
        println!(
            "regions {}",
            json!({
                "trace": expected, "attempts": attempts, "repeats": repeats, "redelivered": redelivered, "misses": misses,
                "kinds": kinds, "elapsed_ms": ms(elapsed),
                "age_at_compare_ms": percentiles(&seen), "age_delivered_ms": percentiles(&delivered),
                "total_ms": percentiles(&total), "compare_copy_ms": percentiles(&compare),
                "encode_ms": percentiles(&encode), "encoded_bytes": percentiles(&bytes),
                "copied_bytes": percentiles(&copied), "images": percentiles(&images),
                "cpu_percent": (after.0 - begin.1.0) as f64 / elapsed.as_nanos() as f64 * 100.0,
                "rss_bytes": after.1, "footprint_bytes": held.1, "retained_bytes": self.preview.retained_bytes(),
                "logical_bytes_written": held.0 - begin.2.0, "against_one_shot": reference,
            })
        );
        assert!(seen.len() >= 30, "{mode}: only {} updates", seen.len());
    }
}

/// Compare reported dirty rectangles with the pixels that really changed.
async fn dirty_rects(backend: &MacosDesktopBackend, scope: &Scope) {
    for mode in [
        "caret", "word", "mark", "repaint", "sparse", "animate", "scroll",
    ] {
        stage(mode).await;
        let mut preview = backend
            .start_preview(scope.clone(), CuaCancellation::new())
            .await
            .unwrap();
        let mut previous = None::<(Duration, Vec<u8>, usize)>;
        let (mut transitions, mut unhinted, mut wrong, mut missed) = (0, 0, 0, 0);
        let (mut changed_share, mut hinted_share) = (vec![], vec![]);
        let start = Instant::now();
        while transitions < 40 && start.elapsed() < Duration::from_secs(5) {
            let read = preview
                .read(|info, pixels| {
                    let rows = (0..info.height)
                        .flat_map(|y| pixels.row(y).unwrap())
                        .copied()
                        .collect::<Vec<u8>>();
                    (info.display_time, rows, info.width)
                })
                .await;
            match read {
                Ok(current) => {
                    let Some(before) = previous.replace(current) else {
                        continue;
                    };
                    let (presented, rows, width) = previous.as_ref().unwrap();
                    if *presented == before.0 {
                        continue;
                    }
                    transitions += 1;
                    // Frames may be skipped, so join every hint in between.
                    let hints = DIRTY
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(at, _)| *at > before.0 && at <= presented)
                        .map(|(_, rects)| rects.clone())
                        .collect::<Vec<_>>();
                    if hints.is_empty() || hints.iter().any(Option::is_none) {
                        unhinted += 1;
                        continue;
                    }
                    let mut dirty = vec![false; width * (rows.len() / width / 4)];
                    for rect in hints.into_iter().flatten().flatten() {
                        let end = |at: f64, limit| (at.ceil() as usize).min(limit);
                        let height = dirty.len() / width;
                        for y in
                            rect.origin.y as usize..end(rect.origin.y + rect.size.height, height)
                        {
                            dirty[y * width + rect.origin.x as usize
                                ..y * width + end(rect.origin.x + rect.size.width, *width)]
                                .fill(true);
                        }
                    }
                    let changed = rows
                        .chunks(4)
                        .zip(before.1.chunks(4))
                        .map(|(a, b)| a != b)
                        .collect::<Vec<_>>();
                    let outside = changed
                        .iter()
                        .zip(&dirty)
                        .filter(|(changed, dirty)| **changed && !**dirty)
                        .count();
                    wrong += usize::from(outside > 0);
                    missed += outside;
                    let share = |pixels: &[bool]| {
                        pixels.iter().filter(|set| **set).count() as f64 / pixels.len() as f64
                            * 100.0
                    };
                    changed_share.push(share(&changed));
                    hinted_share.push(share(&dirty));
                }
                Err(status) => assert!(!status.terminal(), "{mode}: {status:?}"),
            }
        }
        preview.stop().await.unwrap();
        println!(
            "regions {}",
            json!({"dirty_rects": mode, "transitions": transitions, "without_hints": unhinted,
                "transitions_with_missed_pixels": wrong, "missed_pixels": missed,
                "changed_percent": percentiles(&changed_share),
                "hinted_percent": percentiles(&hinted_share)})
        );
    }
    released().await;
}

fn desktop_cover(name: &str) -> image::Rgb<u8> {
    let strip = std::path::PathBuf::from(std::env::var("PREVIEW_EVIDENCE").unwrap()).join(name);
    assert!(
        std::process::Command::new("/usr/sbin/screencapture")
            .args(["-x", "-R1000,300,200,300"])
            .arg(&strip)
            .status()
            .unwrap()
            .success()
    );
    let desktop = image::open(&strip).unwrap().to_rgb8();
    let covered = *desktop.get_pixel(desktop.width() / 2, desktop.height() / 2);
    assert!(covered[2] > 180 && covered[0] < 110, "cover {covered:?}");
    covered
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Sky Box region fixture only"]
async fn live_preview_regions() {
    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    let id: u32 = std::env::var("PREVIEW_WINDOW").unwrap().parse().unwrap();
    let pid: u32 = std::env::var("PREVIEW_PID").unwrap().parse().unwrap();
    let find = || {
        windows::candidates()
            .into_iter()
            .find(|w| {
                w.window_id == id
                    && w.pid == pid as i32
                    && w.title.as_deref() == Some("Region stage")
            })
            .unwrap()
    };
    let mut scope = Scope {
        owner: process_generation(pid).unwrap(),
        window_id: id,
        bounds: find().bounds,
    };
    let backend = MacosDesktopBackend::new();
    // The window is on screen before its opening animation ends and before
    // Accessibility describes it.
    let start = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let bounds = find().bounds;
        if std::mem::replace(&mut scope.bounds, bounds.clone()) != bounds {
            assert!(start.elapsed() < Duration::from_secs(5), "{bounds:?}");
            continue;
        }
        match backend
            .start_preview(scope.clone(), CuaCancellation::new())
            .await
        {
            Ok(preview) => break preview.stop().await.unwrap(),
            Err(status) => {
                let root = backend.ax.preview_root(pid as i32, id).await;
                println!("not shareable yet: {status:?}, {bounds:?}, {root:?}");
                assert!(start.elapsed() < Duration::from_secs(5));
            }
        }
    }
    released().await;

    let artifacts = || {
        std::fs::read_dir(sky_cua_platform::capture_artifacts_dir())
            .map(|entries| entries.count())
            .unwrap_or(0)
    };
    let files = artifacts();
    let baseline = (usage(), resources());
    let mut reader = Reader {
        preview: Reader::share(&backend, &scope).await,
        backend: MacosDesktopBackend::new(),
        scope: scope.clone(),
        canvas: Canvas::default(),
        restarts: 0,
        settled: 0x1700,
    };

    // The desktop shows the cover. The encoded window shows what is under it.
    let before_cover = desktop_cover("before-cover.png");
    let first = reader.verify("first").await;
    let covered = desktop_cover("cover.png");
    let blue = reader
        .canvas
        .pixels()
        .unwrap()
        .pixels()
        .filter(|p| p[2] > 180 && p[0] < 110)
        .count();
    assert_eq!(blue, 0, "pixels from outside the shared window");
    println!(
        "regions {}",
        json!({"scope": {"before_cover": before_cover.0, "desktop_cover": covered.0, "cover_pixels_in_update": blue, "against_one_shot": first}})
    );

    for mode in [
        "caret", "word", "mark", "repaint", "sparse", "animate", "scroll",
    ] {
        reader.trace(mode, false).await;
    }
    reader.trace("mark", true).await;
    reader.trace("word", true).await;

    // Leave out one image. The same check that passed above must now fail.
    let stale = reader.settle().await;
    stage("still 8738").await;
    let mut update = loop {
        match reader
            .preview
            .next(Request::Composite(reader.canvas.held()))
            .await
        {
            Ok(update) if matches!(update.body, Body::Patches { .. }) => break update,
            Ok(_) => {}
            Err(Unavailable::Preview(status)) if !status.terminal() => {}
            Err(error) => panic!("{error:?}"),
        }
    };
    let Body::Patches { images, .. } = &mut update.body else {
        unreachable!()
    };
    images.clear();
    reader.canvas.apply(&update).unwrap();
    let truth = reader.reference().await;
    let pixels = reader.canvas.pixels().unwrap();
    let error = excess(pixels, &truth, &scope);
    assert_eq!(canvas_mark(&reader.canvas), Some(stale));
    assert!(
        error > 2.0 * STALE,
        "a missing patch went unnoticed: {error}"
    );
    println!(
        "regions {}",
        json!({"missing_patch": {"worst_tile_excess": error, "stale_mark": true}})
    );
    reader.canvas.clear();
    reader.verify("reset").await;

    // Images that are read alone.
    stage("mark").await;
    let mut held = reader.canvas.held();
    let (mut crops, mut thumbnails) = (vec![], vec![]);
    let start = Instant::now();
    while (crops.len() < 20 || thumbnails.len() < 10) && start.elapsed() < Duration::from_secs(10) {
        let request = if crops.len() < 20 {
            Request::Standalone(held)
        } else {
            Request::Thumbnail(None)
        };
        match reader.preview.next(request).await {
            Ok(update) => match &update.body {
                Body::Crop { parent, image } => {
                    assert_eq!(Some(*parent), held);
                    let at = image.observed_at(&update.source);
                    let pixels = image::load_from_memory(&image.bytes).unwrap().to_rgb8();
                    let scale = f64::from(pixels.width()) / at.width;
                    let read = mark(&pixels, |x, y| {
                        (
                            ((x + scope.bounds.x - at.x) * scale) as u32,
                            ((y + scope.bounds.y - at.y) * scale) as u32,
                        )
                    });
                    assert!(read.is_some(), "mark missing from the crop at {at:?}");
                    crops.push(image.bytes.len() as f64);
                    held = Some(update.revision());
                }
                Body::Thumbnail(image) => {
                    assert!(image.area.width <= 320 && image.area.height <= 200);
                    thumbnails.push(image.bytes.len() as f64);
                }
                Body::Unchanged { .. } => {}
                other => panic!("{other:?}"),
            },
            Err(Unavailable::Preview(status)) if !status.terminal() => {}
            Err(error) => panic!("{error:?}"),
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(crops.len() == 20 && thumbnails.len() == 10);
    println!(
        "regions {}",
        json!({"crop_bytes": percentiles(&crops), "thumbnail_bytes": percentiles(&thumbnails)})
    );

    // A crop is no base for a composite. Naming one resets to complete.
    let (mut held, mut seen) = (None, vec![]);
    for request in [
        Request::Standalone as fn(_) -> _,
        Request::Standalone,
        Request::Composite,
    ] {
        held = loop {
            assert!(start.elapsed() < Duration::from_secs(20), "{seen:?}");
            match reader.preview.next(request(held)).await {
                Ok(update) if matches!(update.body, Body::Unchanged { .. }) => {}
                Ok(update) => {
                    seen.push(match update.body {
                        Body::Full(_) => "full",
                        Body::Crop { .. } => "crop",
                        _ => "other",
                    });
                    break Some(update.revision());
                }
                Err(Unavailable::Preview(status)) if !status.terminal() => {}
                Err(error) => panic!("{error:?}"),
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
    }
    assert_eq!(seen, ["full", "crop", "full"]);
    println!("regions {}", json!({"composite_after_crop": seen}));

    // Nothing above wrote an artifact. The one-shot path is the control.
    assert_eq!(artifacts(), files);
    let before = resources().0;
    let display = crate::capture::CaptureSource::Window {
        owner: find(),
        children: vec![],
    };
    let shot = crate::capture::capture(
        "region-control",
        display,
        sky_cua_platform::model::CaptureScope::Window,
        None,
    )
    .await
    .unwrap();
    let control = resources().0 - before;
    assert_eq!(artifacts(), files + 1);
    assert!(control > 0);
    drop(shot);
    assert_eq!(artifacts(), files);
    println!(
        "regions {}",
        json!({"one_shot_control_bytes_written": control, "restarts": reader.restarts, "cpu_ns_rss_bytes_writes_footprint": [baseline, (usage(), resources())]})
    );

    // Withdrawal in the middle of an update, then no late delivery.
    let revoked = CuaCancellation::new();
    reader.preview.stop().await.unwrap();
    released().await;
    for delay in 0..20 {
        let signal = if delay == 19 {
            revoked.clone()
        } else {
            CuaCancellation::new()
        };
        let mut preview = RegionPreview::new(
            backend
                .start_preview(scope.clone(), signal.clone())
                .await
                .unwrap(),
            Limits::model(),
        );
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(5 + delay * 4)).await;
            signal.cancel();
        };
        let updates = async {
            loop {
                match preview.next(Request::Composite(None)).await {
                    Ok(_) => assert!(!signal.is_cancelled(), "delivered after withdrawal"),
                    Err(Unavailable::Preview(Status::Revoked)) => break,
                    Err(Unavailable::Preview(status)) if !status.terminal() => {}
                    Err(error) => panic!("{error:?}"),
                }
            }
        };
        tokio::join!(updates, cancel);
        assert_eq!(preview.retained_bytes(), 0);
        preview.stop().await.unwrap();
        released().await;
    }
    println!(
        "regions {}",
        json!({"withdrawals_without_late_delivery": 20})
    );

    // A sheet or a resize ends the share. The old revision cannot be extended.
    for (change, undo) in [("sheet", "dismiss"), ("resize", "reset")] {
        let mut preview = Reader::share(&backend, &scope).await;
        let mut canvas = Canvas::default();
        while canvas.held().is_none() {
            if let Ok(update) = preview.next(Request::Composite(None)).await {
                canvas.apply(&update).unwrap();
            }
        }
        stage(change).await;
        let ended = loop {
            match preview.next(Request::Composite(canvas.held())).await {
                Err(Unavailable::Preview(status)) if status.terminal() => break status,
                Err(Unavailable::Region(fault)) => panic!("{fault:?}"),
                _ => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        };
        assert_eq!(preview.retained_bytes(), 0);
        preview.stop().await.unwrap();
        if change == "sheet" {
            stage(undo).await;
            tokio::time::sleep(Duration::from_millis(600)).await;
        } else {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let scope = Scope {
            bounds: find().bounds,
            ..scope.clone()
        };
        let mut preview = Reader::share(&backend, &scope).await;
        let reset = loop {
            match preview.next(Request::Composite(canvas.held())).await {
                Ok(update) => break update,
                Err(Unavailable::Preview(status)) if !status.terminal() => {}
                Err(error) => panic!("{error:?}"),
            }
        };
        let Body::Full(image) = &reset.body else {
            panic!("{reset:?}");
        };
        assert_eq!(image.observed_at(&reset.source), scope.bounds);
        assert!(reset.revision().generation > canvas.held().unwrap().generation);
        canvas.apply(&reset).unwrap();
        println!(
            "regions {}",
            json!({"ended_by": change, "status": format!("{ended:?}"), "reset_bounds": [scope.bounds.x, scope.bounds.y, scope.bounds.width, scope.bounds.height]})
        );
        preview.stop().await.unwrap();
        if change == "resize" {
            stage(undo).await;
        }
    }
    released().await;
    dirty_rects(&backend, &scope).await;
}
