use std::ptr::NonNull;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use objc2_core_foundation::{CFArray, CFDictionary, CFRetained, CFString, CFType, CGRect};
use objc2_core_graphics::CGRectMakeWithDictionaryRepresentation;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    kCVPixelFormatType_32BGRA,
};
use objc2_screen_capture_kit::SCStreamFrameInfoDirtyRects;
use sky_cua_platform::model::CuaCancellation;
use sky_cua_platform::process::darwin::ProcessGeneration;
use tokio::sync::mpsc;

use super::super::latest::{Frame, Latest};
use super::super::native::Surface;
use super::super::{Scope, Session};
use super::*;
use sky_cua_macos_core::clock::now;

/// Dirty rectangles as reported, by presentation time. Evaluated in the guest
/// and never used to decide what changed.
pub static DIRTY: Mutex<Vec<(Duration, Option<Vec<CGRect>>)>> = Mutex::new(vec![]);

pub fn record_dirty(presented: Duration, frame: &CFDictionary<CFString, CFType>) {
    // SAFETY: SCK documents an array of CGRect dictionaries under this key.
    let rects = unsafe {
        frame
            .get_unchecked(SCStreamFrameInfoDirtyRects.as_ref())
            .and_then(|value| value.downcast_ref::<CFArray>())
            .map(|rects| {
                let rects: &CFArray<CFDictionary> = rects.cast_unchecked();
                rects
                    .iter()
                    .map(|value| {
                        let mut rect = CGRect::default();
                        assert!(CGRectMakeWithDictionaryRepresentation(
                            Some(&value),
                            &mut rect
                        ));
                        rect
                    })
                    .collect()
            })
    };
    DIRTY.lock().unwrap().push((presented, rects));
}

static GATE: Mutex<Option<std::sync::mpsc::Receiver<()>>> = Mutex::new(None);
static ENTERED: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, Copy)]
pub enum Step {
    Compare,
    Encode,
    Done,
}

/// When the latest update reached each step, and the bytes it copied.
pub static STEPS: Mutex<([Option<Instant>; 3], usize)> = Mutex::new(([None; 3], 0));

pub fn copied(bytes: usize) {
    STEPS.lock().unwrap().1 = bytes;
}

/// Tests can hold the encoder after its pixels were copied.
pub fn reached(step: Step) {
    STEPS.lock().unwrap().0[step as usize] = Some(Instant::now());
    if !matches!(step, Step::Encode) {
        return;
    }
    ENTERED.fetch_add(1, Ordering::SeqCst);
    let gate = GATE.lock().unwrap().take();
    if let Some(gate) = gate {
        let _ = gate.recv();
    }
}

fn hold_encoder() -> std::sync::mpsc::Sender<()> {
    let (release, gate) = std::sync::mpsc::channel();
    *GATE.lock().unwrap() = Some(gate);
    release
}

pub fn buffer(
    width: usize,
    height: usize,
    paint: impl Fn(usize, usize) -> [u8; 4],
) -> CFRetained<CVPixelBuffer> {
    // SAFETY: a new BGRA buffer, written only while locked and within its rows.
    unsafe {
        let mut raw = std::ptr::null_mut();
        assert_eq!(
            CVPixelBufferCreate(
                None,
                width,
                height,
                kCVPixelFormatType_32BGRA,
                None,
                NonNull::from(&mut raw),
            ),
            0
        );
        let buffer = CFRetained::from_raw(NonNull::new(raw).unwrap());
        assert_eq!(
            CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags(0)),
            0
        );
        let base = CVPixelBufferGetBaseAddress(&buffer).cast::<u8>();
        let stride = CVPixelBufferGetBytesPerRow(&buffer);
        for y in 0..height {
            let row = std::slice::from_raw_parts_mut(base.add(y * stride), width * 4);
            for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                *pixel = paint(x, y);
            }
        }
        CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags(0));
        buffer
    }
}

/// These tests share the encoder gate and the process-wide stream limit, so one
/// runs at a time. Take this before `share`, so that it is dropped last.
async fn turn() -> tokio::sync::MutexGuard<'static, ()> {
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let turn = TURN.lock().await;
    super::super::tests::released().await;
    *GATE.lock().unwrap() = None;
    ENTERED.store(0, Ordering::SeqCst);
    turn
}

/// The production reader over synthetic buffers. Its ownership checks always
/// succeed, so each test decides what goes wrong and when.
fn share() -> (RegionPreview, Arc<Session>, Arc<AtomicUsize>) {
    let session = Arc::new(Session {
        scope: Scope {
            owner: ProcessGeneration {
                pid: 7,
                started_at_micros: 42,
            },
            window_id: 3,
            bounds: crate::coords::desktop_rect(-640., 20., 320., 200.),
        },
        generation: 9,
        latest: Mutex::new(Latest::new(now())),
        received: tokio::sync::Notify::new(),
        revoked: CuaCancellation::new(),
        stop: CuaCancellation::new(),
    });
    let (reads, mut requests) = mpsc::channel::<oneshot::Sender<()>>(1);
    let (finish, closed) = oneshot::channel();
    let checks = Arc::new(AtomicUsize::new(0));
    let checked = checks.clone();
    let stop = session.stop.clone();
    tokio::spawn(async move {
        let answer = async {
            while let Some(reply) = requests.recv().await {
                let _ = reply.send(());
                checked.fetch_add(1, Ordering::SeqCst);
            }
        };
        tokio::select! {
            () = answer => {}
            _ = stop.cancelled() => {}
        }
        let _ = finish.send(Ok(()));
    });
    let preview = Preview {
        session: session.clone(),
        reads,
        closed,
    };
    let limits = Limits::model();
    (RegionPreview::new(preview, limits), session, checks)
}

/// A grey window with a block whose shade identifies the frame.
fn present(session: &Session, shade: u8) {
    let buffer = buffer(640, 400, |x, y| {
        if (320..352).contains(&x) && (160..192).contains(&y) {
            [shade, shade, shade, 255]
        } else {
            [200, 200, 200, 255]
        }
    });
    let presented = now();
    session.slot().push(
        Frame {
            info: FrameInfo {
                scope: session.scope.clone(),
                generation: session.generation,
                sequence: 0,
                display_time: presented,
                status: Status::Complete,
                content_rect: [0., 0., 320., 200.],
                scale: 2.,
                width: 640,
                height: 400,
            },
            surface: Surface::synthetic(buffer),
        },
        presented,
    );
}

fn shade(canvas: &Canvas) -> u8 {
    canvas.pixels().unwrap().get_pixel(336, 176)[0]
}

/// Wait until the copied pixels are in the encoder and the reader has
/// finished its own two ownership checks.
async fn encoder_holds(checks: &AtomicUsize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while ENTERED.load(Ordering::SeqCst) == 0 || checks.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_small_change_crosses_the_preview_as_one_patch() {
    let _turn = turn().await;
    let (mut preview, session, _) = share();
    let mut canvas = Canvas::default();
    present(&session, 40);
    let full = preview
        .next(Request::Composite(canvas.held()))
        .await
        .unwrap();
    assert!(matches!(full.body, Body::Full(_)));
    canvas.apply(&full).unwrap();
    assert!(shade(&canvas).abs_diff(40) <= 2);

    present(&session, 220);
    let patch = preview
        .next(Request::Composite(canvas.held()))
        .await
        .unwrap();
    let Body::Patches { parent, images } = &patch.body else {
        panic!("{patch:?}");
    };
    assert_eq!((*parent, images.len()), (full.revision(), 1));
    let at = images[0].observed_at(&patch.source);
    assert_eq!((at.x, at.y, at.width, at.height), (-480., 100., 16., 16.));
    canvas.apply(&patch).unwrap();
    assert!(shade(&canvas).abs_diff(220) <= 2);
    assert!(preview.retained_bytes() <= 2 * 20 * 13 * 8);

    present(&session, 220);
    let same = preview
        .next(Request::Composite(canvas.held()))
        .await
        .unwrap();
    assert!(matches!(same.body, Body::Unchanged { .. }), "{same:?}");
    assert!(same.source.presented > patch.source.presented);
    preview.stop().await.unwrap();
}

#[tokio::test]
async fn losing_the_share_during_encoding_discards_the_update() {
    let _turn = turn().await;
    let (mut preview, session, checks) = share();
    present(&session, 40);
    let held = preview
        .next(Request::Composite(None))
        .await
        .unwrap()
        .revision();
    assert!(preview.retained_bytes() > 0);
    checks.store(0, Ordering::SeqCst);
    ENTERED.store(0, Ordering::SeqCst);

    present(&session, 90);
    let release = hold_encoder();
    let (result, ()) = tokio::join!(preview.next(Request::Composite(Some(held))), async {
        encoder_holds(&checks).await;
        session.revoked.cancel();
        release.send(()).unwrap();
    });
    assert!(matches!(result, Err(Unavailable::Preview(Status::Revoked))));
    assert_eq!(preview.retained_bytes(), 0);
    present(&session, 41);
    assert!(matches!(
        preview.next(Request::Composite(None)).await,
        Err(Unavailable::Preview(Status::Revoked))
    ));
}

#[tokio::test]
async fn a_pause_during_encoding_keeps_the_previous_revision_usable() {
    let _turn = turn().await;
    let (mut preview, session, checks) = share();
    present(&session, 40);
    let full = preview.next(Request::Composite(None)).await.unwrap();
    checks.store(0, Ordering::SeqCst);
    ENTERED.store(0, Ordering::SeqCst);

    present(&session, 90);
    let release = hold_encoder();
    let request = Request::Composite(Some(full.revision()));
    let (result, ()) = tokio::join!(preview.next(request), async {
        encoder_holds(&checks).await;
        session.slot().validated_again(now());
        release.send(()).unwrap();
    });
    assert!(matches!(result, Err(Unavailable::Preview(Status::Stale))));

    present(&session, 220);
    let patch = preview.next(request).await.unwrap();
    assert!(matches!(patch.body, Body::Patches { parent, .. } if parent == full.revision()));
}

#[tokio::test]
async fn a_slow_encoder_never_delivers_an_old_frame() {
    let _turn = turn().await;
    let (mut preview, session, checks) = share();
    present(&session, 40);
    let release = hold_encoder();
    let (result, ()) = tokio::join!(preview.next(Request::Composite(None)), async {
        encoder_holds(&checks).await;
        tokio::time::sleep(MAX_AGE).await;
        release.send(()).unwrap();
    });
    assert!(matches!(result, Err(Unavailable::Preview(Status::Stale))));
}

#[tokio::test]
async fn an_abandoned_call_keeps_the_only_encoder_until_it_notices() {
    let _turn = turn().await;
    let (mut preview, session, checks) = share();
    present(&session, 40);
    let release = hold_encoder();
    tokio::select! {
        result = preview.next(Request::Composite(None)) => panic!("{result:?}"),
        () = encoder_holds(&checks) => {}
    }
    for _ in 0..20 {
        let waiting = preview.next(Request::Composite(None));
        assert!(
            tokio::time::timeout(Duration::from_millis(2), waiting)
                .await
                .is_err()
        );
    }
    assert_eq!(ENTERED.load(Ordering::SeqCst), 1);
    release.send(()).unwrap();
    present(&session, 220);
    let full = preview.next(Request::Composite(None)).await.unwrap();
    let mut canvas = Canvas::default();
    canvas.apply(&full).unwrap();
    assert!(shade(&canvas).abs_diff(220) <= 2);
    assert_eq!(ENTERED.load(Ordering::SeqCst), 2);
}
