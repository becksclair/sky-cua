//! Reproducible costs on synthetic frames. Run an optimized build alone:
//!
//! `cargo nextest run --release -p sky-cua-capture --run-ignored only --no-capture region_costs`
//!
//! Each row reports wall time and the CPU time of the working thread. The two
//! diverge on a busy host, and only the CPU column is then comparable.

use std::time::{Duration, Instant};

use base64::Engine as _;

use super::fixture::{Frame, Scene};
use super::tests::psnr;
use super::*;

const RUNS: usize = 40;

fn cpu() -> Duration {
    // SAFETY: valid output storage for the calling thread's clock.
    unsafe {
        let mut time = std::mem::zeroed::<libc::timespec>();
        assert_eq!(
            libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time),
            0
        );
        Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
    }
}

#[derive(Default)]
struct Times {
    wall: Vec<Duration>,
    cpu: Vec<Duration>,
}

impl Times {
    fn run<R>(&mut self, work: impl FnOnce() -> R) -> R {
        let (wall, start) = (Instant::now(), cpu());
        let result = std::hint::black_box(work());
        self.cpu.push(cpu() - start);
        self.wall.push(wall.elapsed());
        result
    }
}

impl std::fmt::Display for Times {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for mut times in [self.wall.clone(), self.cpu.clone()] {
            times.sort();
            let at = |percent: usize| {
                times[(times.len() * percent).div_ceil(100) - 1].as_secs_f64() * 1000.0
            };
            write!(f, " {:7.2} {:7.2}", at(50), at(95))?;
        }
        Ok(())
    }
}

fn source(frame: &Frame, scale: u32, sequence: u64) -> Source {
    frame.source(sequence, scale)
}

/// Full conversion, resize, file and inline delivery as one-shot capture does.
fn one_shot(scale: u32, frame: &Frame) {
    let dir = std::env::temp_dir().join(format!("sky-cua-region-cost-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let [mut convert, mut prepare, mut reuse, mut inline] = <[Times; 4]>::default();
    let size = (frame.width, frame.height);
    for _ in 0..RUNS {
        let rgb = convert.run(|| render::area(frame, size, size, Area::of(size)).unwrap());
        let saved = prepare.run(|| {
            crate::prepare_model_capture_from_image(&dir, "cost", rgb.into(), None, None).unwrap()
        });
        let bytes = reuse.run(|| {
            let current = std::fs::read(&saved.path).unwrap();
            assert_eq!(current, std::fs::read(&saved.path).unwrap());
            current
        });
        inline.run(|| base64::engine::general_purpose::STANDARD.encode(bytes));
    }
    std::fs::remove_dir_all(dir).unwrap();
    for (name, times) in [
        ("convert all", convert),
        ("resize, encode, write", prepare),
        ("reuse read and compare", reuse),
        ("inline base64", inline),
    ] {
        println!("one-shot {scale}x {name:24}{times}");
    }
}

fn updates(scale: u32) {
    let before = Scene::new((1440, 900), scale);
    let first = before.draw();
    one_shot(scale, &first);
    for (name, after) in before.changes() {
        let second = after.draw();
        for composite in [true, false] {
            let request = |base| {
                if composite {
                    Request::Composite(base)
                } else {
                    Request::Standalone(base)
                }
            };
            let [mut prepare, mut encode] = <[Times; 2]>::default();
            let mut last = None;
            for _ in 0..RUNS {
                let mut regions = Regions::new(Limits::model());
                let base = regions
                    .prepare(source(&first, scale, 1), &first, Request::Thumbnail(None))
                    .unwrap();
                let mut base = base.encode(|| true).unwrap();
                // Mark the base complete without paying for its image.
                base.update.body = Body::Full(base.update.images()[0].clone());
                let held = regions.publish(base).revision();
                let draft = prepare.run(|| {
                    regions
                        .prepare(source(&second, scale, 2), &second, request(Some(held)))
                        .unwrap()
                });
                let copied = draft.copied_bytes();
                let update = encode.run(|| draft.encode(|| true).unwrap()).update;
                last = Some((copied, update));
            }
            let (copied, update) = last.unwrap();
            let kind = match update.body {
                Body::Unchanged { .. } => "unchanged",
                Body::Patches { .. } => "patches",
                Body::Crop { .. } => "crop",
                Body::Thumbnail(_) => "thumbnail",
                Body::Full(_) => "full",
            };
            println!(
                "update {scale}x {name:10}{kind:10}{:2} images {:8} copied {:7} encoded, prepare{prepare}, encode{encode}",
                update.images().len(),
                copied,
                update.encoded_bytes()
            );
        }
    }
}

/// What deciding "unchanged" costs when the last frame is kept instead.
fn kept_copy(scale: u32) {
    let frames = [(); 2].map(|()| Scene::new((1440, 900), scale).draw());
    let copy = |frame: &Frame| {
        (0..frame.height as usize)
            .flat_map(|y| frame.row(y).unwrap())
            .copied()
            .collect::<Vec<u8>>()
    };
    let kept = copy(&frames[0]);
    let [mut hash, mut compare] = <[Times; 2]>::default();
    let regions = Regions::new(Limits::model());
    let size = (frames[0].width, frames[0].height);
    for _ in 0..RUNS {
        hash.run(|| regions.hash_tiles(&frames[1], size).unwrap());
        compare.run(|| {
            kept.chunks(size.0 as usize * 4)
                .enumerate()
                .all(|(y, row)| frames[1].row(y) == Some(row))
        });
    }
    let tiles = size.0.div_ceil(TILE) * size.1.div_ceil(TILE) * 8;
    println!("scan {scale}x hash, keeps {tiles} bytes        {hash}");
    println!(
        "scan {scale}x compare, keeps {} bytes {compare}",
        kept.len()
    );
}

/// Patches over an increasing share of the same image.
fn break_even() {
    let frame = Scene::new((1440, 900), 1).draw();
    let size = (frame.width, frame.height);
    let encode = |areas: &[Area]| {
        let mut times = Times::default();
        let mut bytes = 0;
        for _ in 0..RUNS / 2 {
            bytes = times.run(|| {
                areas
                    .iter()
                    .map(|area| {
                        let rgb = render::area(&frame, size, size, *area).unwrap();
                        encode_rgb(&rgb, ModelScreenshotFormat::Webp, 85, WEBP_METHOD)
                            .unwrap()
                            .len()
                    })
                    .sum::<usize>()
            });
        }
        (bytes, times)
    };
    for patches in [1, 4, 8] {
        for percent in [1, 2, 5, 10, 25, 40, 50, 60, 70, 80, 90, 100] {
            let height = (900 * percent / 100 / patches).max(1);
            let areas = (0..patches)
                .map(|i| Area {
                    x: 0,
                    y: i * 900 / patches,
                    width: 1440,
                    height,
                })
                .collect::<Vec<_>>();
            let (bytes, times) = encode(&areas);
            println!("share {patches} patches {percent:3}% {bytes:7} bytes{times}");
        }
    }
}

/// How much quality and size a faster encoder setting gives up.
fn encoder_effort() {
    for scale in [1, 2] {
        let frame = Scene::new((1440, 900), scale).draw();
        let size = (frame.width, frame.height);
        let [mut average, mut lanczos] = <[Times; 2]>::default();
        let mut rgb = RgbImage::new(1, 1);
        for _ in 0..RUNS / 2 {
            rgb = average
                .run(|| render::area(&frame, size, (1440, 900), Area::of((1440, 900))).unwrap());
            if scale > 1 {
                let full = render::area(&frame, size, size, Area::of(size)).unwrap();
                lanczos.run(|| {
                    image::DynamicImage::from(full)
                        .resize(1440, 900, crate::MODEL_SCREENSHOT_FILTER)
                        .to_rgb8()
                });
            }
        }
        println!("scale {scale}x area average{average}");
        if scale > 1 {
            println!("scale {scale}x lanczos     {lanczos}");
        }
        for method in 0..=4 {
            let mut config = webp::WebPConfig::new().unwrap();
            config.quality = 85.0;
            config.method = method;
            let mut times = Times::default();
            let mut bytes = vec![];
            for _ in 0..RUNS / 2 {
                bytes = times.run(|| {
                    webp::Encoder::from_rgb(rgb.as_raw(), 1440, 900)
                        .encode_advanced(&config)
                        .unwrap()
                        .to_vec()
                });
            }
            let decoded = image::load_from_memory(&bytes).unwrap().to_rgb8();
            println!(
                "webp {scale}x method {method} {:7} bytes {:.2} dB{times}",
                bytes.len(),
                psnr(&decoded, &rgb)
            );
        }
    }
}

#[test]
#[ignore = "measurement, run optimized and alone"]
fn region_costs() {
    println!("times: wall p50, wall p95, thread CPU p50, thread CPU p95, in ms");
    for scale in [1, 2] {
        updates(scale);
        kept_copy(scale);
    }
    break_even();
    encoder_effort();
}
