//! SCStream owns its output queue. Never do IPC, encoding or a pixel lock there.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_core_foundation::{
    CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGRect,
};
use objc2_core_graphics::CGRectMakeWithDictionaryRepresentation;
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetDataSize, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_32BGRA,
};
use objc2_foundation::{NSError, NSObject, NSObjectProtocol, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCFrameStatus, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamFrameInfoContentRect, SCStreamFrameInfoContentScale, SCStreamFrameInfoDisplayTime,
    SCStreamFrameInfoScaleFactor, SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType,
};
use tokio::sync::{SemaphorePermit, oneshot};

use super::{FrameInfo, Session, Status, latest::Frame, sck};

#[allow(deprecated)]
fn mach_time(ticks: u64) -> Duration {
    static TIMEBASE: OnceLock<libc::mach_timebase_info> = OnceLock::new();
    let ratio = TIMEBASE.get_or_init(|| {
        let mut info = libc::mach_timebase_info { numer: 0, denom: 1 };
        // SAFETY: valid output storage; ratio is fixed for this boot.
        unsafe { libc::mach_timebase_info(&mut info) };
        info
    });
    let ns = u128::from(ticks) * u128::from(ratio.numer) / u128::from(ratio.denom);
    Duration::from_nanos(ns.try_into().unwrap_or(u64::MAX))
}

#[allow(deprecated)]
pub(super) fn now() -> Duration {
    // SAFETY: no preconditions. Same clock as SCStreamFrameInfoDisplayTime.
    mach_time(unsafe { libc::mach_absolute_time() })
}

#[derive(Clone)]
pub(super) struct Surface {
    buffer: CFRetained<CVPixelBuffer>,
    // A blocked consumer still counts against admission after disconnect.
    _permit: Arc<SemaphorePermit<'static>>,
}

// SAFETY: SCK supplies immutable BGRA surfaces. A retained buffer keeps its
// pool slot alive. Only the single subscriber locks it, always read-only.
unsafe impl Send for Surface {}

impl Surface {
    #[cfg(test)]
    pub fn synthetic(buffer: CFRetained<CVPixelBuffer>) -> Self {
        let permit = super::STREAMS.try_acquire().unwrap();
        Self {
            buffer,
            _permit: Arc::new(permit),
        }
    }

    pub fn with_pixels<R>(&self, consume: impl FnOnce(Pixels<'_>) -> R) -> Result<R, Status> {
        struct Lock<'a>(&'a CVPixelBuffer);
        impl Drop for Lock<'_> {
            fn drop(&mut self) {
                // SAFETY: paired with the successful read lock below.
                unsafe {
                    CVPixelBufferUnlockBaseAddress(self.0, CVPixelBufferLockFlags::ReadOnly);
                }
            }
        }
        let buffer = &self.buffer;
        // SAFETY: the retained pixel buffer remains alive throughout the call.
        if unsafe { CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly) } != 0 {
            return Err(Status::Incomplete);
        }
        let _lock = Lock(buffer);
        let width = CVPixelBufferGetWidth(buffer);
        let height = CVPixelBufferGetHeight(buffer);
        let stride = CVPixelBufferGetBytesPerRow(buffer);
        if CVPixelBufferGetBaseAddress(buffer).is_null()
            || stride < width * 4
            || stride
                .checked_mul(height)
                .is_none_or(|n| n > CVPixelBufferGetDataSize(buffer))
        {
            return Err(Status::Incomplete);
        }
        Ok(consume(Pixels {
            buffer,
            stride,
            width,
            height,
        }))
    }
}

/// Visible BGRA bytes only. Do not expose row padding.
pub struct Pixels<'a> {
    buffer: &'a CVPixelBuffer,
    stride: usize,
    width: usize,
    height: usize,
}

impl Pixels<'_> {
    pub fn row(&self, y: usize) -> Option<&[u8]> {
        if y >= self.height {
            return None;
        }
        // SAFETY: with_pixels checked the layout against the backing
        // allocation and holds the read lock for this entire borrow.
        unsafe {
            let ptr = CVPixelBufferGetBaseAddress(self.buffer).cast::<u8>();
            Some(std::slice::from_raw_parts(
                ptr.add(y * self.stride),
                self.width * 4,
            ))
        }
    }
}

#[cfg(test)]
pub(super) static PEAK_HANDLES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
#[derive(Default, Debug)]
pub(super) struct Timing {
    complete: usize,
    future_at_entry: usize,
    future_at_admission: usize,
}

#[cfg(test)]
pub(super) static TIMING: std::sync::LazyLock<Mutex<Timing>> =
    std::sync::LazyLock::new(Mutex::default);

#[derive(Clone)]
struct Output {
    producer: u64,
    session: Arc<Session>,
    width: usize,
    height: usize,
    scale: f64,
    permit: Arc<SemaphorePermit<'static>>,
}

define_class!(
    // SAFETY: NSObject has no extra subclass requirements. All output state
    // is immutable or synchronized; delegates may run on any SCK queue.
    #[unsafe(super = NSObject)]
    #[name = "SkyCUAPreviewOutput"]
    #[ivars = Output]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl SCStreamOutput for Delegate {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn sample(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            #[cfg(test)]
            let entered = now();
            let output = self.ivars();
            let session = &output.session;
            if kind != SCStreamOutputType::Screen || session.check().is_err() {
                return;
            }
            let frame = output.frame(sample);
            #[cfg(test)]
            if let Ok(frame) = &frame {
                PEAK_HANDLES.fetch_max(
                    Arc::strong_count(&output.permit) - 1,
                    std::sync::atomic::Ordering::Relaxed,
                );
                if let Ok(mut timing) = TIMING.lock() {
                    timing.complete += 1;
                    timing.future_at_entry += usize::from(frame.info.display_time > entered);
                }
            }
            output.receive(frame);
        }
    }

    unsafe impl SCStreamDelegate for Delegate {
        #[unsafe(method(stream:didStopWithError:))]
        fn failed(&self, _stream: &SCStream, _error: &NSError) {
            self.ivars().receive(Err(Status::Lost));
        }

        #[unsafe(method(streamDidBecomeInactive:))]
        fn inactive(&self, _stream: &SCStream) {
            self.ivars().receive(Err(Status::Lost));
        }

        #[unsafe(method(outputVideoEffectDidStartForStream:))]
        fn video_effect(&self, _stream: &SCStream) {
            self.ivars().receive(Err(Status::Suspended));
        }
    }
);

impl Output {
    fn receive(&self, sample: Result<Frame<Surface>, Status>) {
        let mut slot = self.session.slot();
        let admitted = now();
        #[cfg(test)]
        if let Ok(frame) = &sample
            && let Ok(mut timing) = TIMING.lock()
        {
            timing.future_at_admission += usize::from(frame.info.display_time > admitted);
        }
        slot.receive(self.producer, sample, admitted);
        let status = slot.status;
        drop(slot);
        if status.terminal() {
            self.session.stop.cancel();
        } else if status == Status::Complete {
            self.session.received.notify_waiters();
        }
    }

    fn frame(&self, sample: &CMSampleBuffer) -> Result<Frame<Surface>, Status> {
        // SAFETY: SCK delivers a live sample and immutable frame attachments
        // for the duration of this callback. Retain only the image buffer.
        unsafe {
            if !sample.is_valid() {
                return Err(Status::Incomplete);
            }
            let attachments: CFRetained<CFArray<CFDictionary<CFString, CFType>>> =
                CFRetained::cast_unchecked(
                    sample
                        .sample_attachments_array(false)
                        .ok_or(Status::Incomplete)?,
                );
            if attachments.len() != 1 {
                return Err(Status::Incomplete);
            }
            let dict = attachments.get_unchecked(0);
            let number = |key: &NSString| {
                dict.get_unchecked(key.as_ref())
                    .and_then(|v| v.downcast_ref::<CFNumber>())
                    .ok_or(Status::Incomplete)
            };
            match number(SCStreamFrameInfoStatus)?
                .as_i64()
                .map(|n| SCFrameStatus(n as isize))
            {
                Some(SCFrameStatus::Complete) => {}
                Some(SCFrameStatus::Idle) => return Err(Status::Idle),
                Some(SCFrameStatus::Blank) => return Err(Status::Blank),
                Some(SCFrameStatus::Suspended) => return Err(Status::Suspended),
                Some(SCFrameStatus::Stopped) => return Err(Status::Stopped),
                Some(SCFrameStatus::Started) => return Err(Status::Starting),
                _ => return Err(Status::Incomplete),
            }
            if !sample.data_is_ready() {
                return Err(Status::Incomplete);
            }
            let ticks = number(SCStreamFrameInfoDisplayTime)?
                .as_i64()
                .filter(|t| *t > 0)
                .ok_or(Status::Incomplete)?;
            let scale = number(SCStreamFrameInfoScaleFactor)?
                .as_f64()
                .ok_or(Status::Incomplete)?;
            let content_scale = number(SCStreamFrameInfoContentScale)?
                .as_f64()
                .ok_or(Status::Incomplete)?;
            let mut rect = CGRect::default();
            let value = dict
                .get_unchecked(SCStreamFrameInfoContentRect.as_ref())
                .and_then(|v| v.downcast_ref::<CFDictionary>())
                .ok_or(Status::Incomplete)?;
            if !CGRectMakeWithDictionaryRepresentation(Some(value), &mut rect) {
                return Err(Status::Incomplete);
            }
            #[cfg(test)]
            super::regions::record_dirty(mach_time(ticks as u64), dict);
            let buffer = sample.image_buffer().ok_or(Status::Incomplete)?;
            let bounds = &self.session.scope.bounds;
            if CVPixelBufferGetPixelFormatType(&buffer) != kCVPixelFormatType_32BGRA
                || CVPixelBufferGetWidth(&buffer) != self.width
                || CVPixelBufferGetHeight(&buffer) != self.height
                || scale != self.scale
                || content_scale != 1.0
                || rect.origin.x != 0.0
                || rect.origin.y != 0.0
                || rect.size.width != bounds.width
                || rect.size.height != bounds.height
            {
                #[cfg(test)]
                eprintln!(
                    "unexpected frame geometry {rect:?}, scale={scale}, content_scale={content_scale}, expected {bounds:?} @ {}",
                    self.scale
                );
                return Err(Status::Lost);
            }
            Ok(Frame {
                surface: Surface {
                    buffer,
                    _permit: self.permit.clone(),
                },
                info: FrameInfo {
                    scope: self.session.scope.clone(),
                    generation: self.session.generation,
                    sequence: 0,
                    display_time: mach_time(ticks as u64),
                    status: Status::Complete,
                    content_rect: [
                        rect.origin.x,
                        rect.origin.y,
                        rect.size.width,
                        rect.size.height,
                    ],
                    scale,
                    width: self.width,
                    height: self.height,
                },
            })
        }
    }
}

pub(super) struct Stream {
    filter: Retained<SCContentFilter>,
    config: Retained<SCStreamConfiguration>,
    stream: Retained<SCStream>,
    delegate: Retained<Delegate>,
    started: bool,
}

// SAFETY: one owner serializes all SCStream operations. ScreenCaptureKit
// allows calls on arbitrary queues and the delegate synchronizes its state.
unsafe impl Send for Stream {}

impl Stream {
    pub fn new(
        request: sck::CaptureRequest,
        session: Arc<Session>,
        permit: SemaphorePermit<'static>,
    ) -> Result<Self, Status> {
        let sck::CaptureRequest {
            objects: sck::Sendable((filter, config)),
            width,
            height,
            scale,
            ..
        } = request;
        if !objc2::available!(macos = 14.2) || width.saturating_mul(height) > 16_777_216 {
            return Err(Status::Unsupported);
        }
        // SAFETY: fresh single-window request, private serial output queue.
        // Never install a display filter or request audio/microphone output.
        autoreleasepool(|_| unsafe {
            config.setIncludeChildWindows(false);
            config.setPixelFormat(kCVPixelFormatType_32BGRA);
            config.setQueueDepth(4);
            config.setMinimumFrameInterval(CMTime::new(1, 30));
            let this = Delegate::alloc().set_ivars(Output {
                producer: 0,
                session,
                width,
                height,
                scale,
                permit: Arc::new(permit),
            });
            let delegate: Retained<Delegate> = msg_send![super(this), init];
            let stream = Self::attach(&filter, &config, &delegate)?;
            Ok(Self {
                filter,
                config,
                stream,
                delegate,
                started: false,
            })
        })
    }

    fn attach(
        filter: &SCContentFilter,
        config: &SCStreamConfiguration,
        delegate: &Delegate,
    ) -> Result<Retained<SCStream>, Status> {
        // SAFETY: immutable exact-window request and a private serial queue.
        autoreleasepool(|_| unsafe {
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                filter,
                config,
                Some(ProtocolObject::from_ref(delegate)),
            );
            let queue = DispatchQueue::new("sky.cua.preview", None);
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(delegate),
                    SCStreamOutputType::Screen,
                    Some(&queue),
                )
                .map_err(|_| Status::Lost)?;
            Ok(stream)
        })
    }

    /// Retire the old output before requesting a fresh first frame. The
    /// supervisor revalidates the original root while capture is stopped.
    pub async fn retire(&mut self) -> Result<(), Status> {
        // SAFETY: this is the same output we registered on this stream.
        unsafe {
            self.stream
                .removeStreamOutput_type_error(
                    ProtocolObject::from_ref(&*self.delegate),
                    SCStreamOutputType::Screen,
                )
                .map_err(|_| Status::Lost)?;
        }
        self.stop().await
    }

    pub async fn restart(&mut self) -> Result<(), Status> {
        debug_assert!(!self.started);
        let mut output = self.delegate.ivars().clone();
        output.session.check()?;
        output.producer = output.session.slot().producer;
        let this = Delegate::alloc().set_ivars(output);
        // SAFETY: Delegate is an NSObject subclass with initialized ivars.
        let delegate: Retained<Delegate> = unsafe { msg_send![super(this), init] };
        self.stream = Self::attach(&self.filter, &self.config, &delegate)?;
        self.delegate = delegate;
        self.start().await
    }

    pub async fn start(&mut self) -> Result<(), Status> {
        self.started = true;
        self.transition(true).await
    }

    pub async fn stop(&mut self) -> Result<(), Status> {
        if !self.started {
            return Ok(());
        }
        let result = self.transition(false).await;
        self.started = result.is_err();
        result
    }

    async fn transition(&mut self, start: bool) -> Result<(), Status> {
        let (tx, rx) = oneshot::channel();
        {
            let tx = Mutex::new(Some(tx));
            let pending = start.then(|| self.stream.clone());
            let block = RcBlock::new(move |error: *mut NSError| {
                let Some(tx) = tx.lock().ok().and_then(|mut slot| slot.take()) else {
                    return;
                };
                if tx.send(error.is_null()).is_err()
                    && error.is_null()
                    && let Some(stream) = &pending
                {
                    // SAFETY: a late successful start can race our earlier
                    // stop request. The block still owns this stream.
                    unsafe { stream.stopCaptureWithCompletionHandler(None) };
                }
            });
            // SAFETY: SCK copies the completion block before returning.
            unsafe {
                if start {
                    self.stream.startCaptureWithCompletionHandler(Some(&block));
                } else {
                    self.stream.stopCaptureWithCompletionHandler(Some(&block));
                }
            }
        }
        match tokio::time::timeout(Duration::from_secs(5), rx).await {
            Ok(Ok(true)) => Ok(()),
            _ => Err(Status::Lost),
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: disconnect the same output we registered. Request stop
        // even on runtime teardown, when the normal shutdown future is lost.
        unsafe {
            if self.started {
                self.stream.stopCaptureWithCompletionHandler(None);
            }
            let _ = self.stream.removeStreamOutput_type_error(
                ProtocolObject::from_ref(&*self.delegate),
                SCStreamOutputType::Screen,
            );
        }
    }
}
