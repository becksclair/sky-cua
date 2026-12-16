//! Optional macOS benchmark markers. A fresh file belongs to one daemon and
//! its renderer. The serial replay assigns run and step IDs on export.
//! Delayed renderer events carry the dispatch call ID across process boundaries.
#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Queue,
    Writer,
    Validation,
    FinalValidation,
    Dispatch,
    CursorPublish,
    CursorReceive,
    CursorDraw,
    Present,
    Lost,
    BarrierStart,
    BarrierEnd,
    CaptureStart,
    Frame,
    EncodeStart,
    EncodeEnd,
    CopyStart,
    CopyEnd,
    AxTrip,
    AxActionReturn,
    AxEffectRead,
    AxStart,
    AxEnd,
    Retry,
    CacheHit,
}

#[cfg(not(target_os = "macos"))]
pub fn record(_: u64, _: Event) {}

#[cfg(target_os = "macos")]
pub use guest::record;

#[cfg(target_os = "macos")]
mod guest {
    use super::Event;
    use std::{
        fs::OpenOptions,
        io::Write,
        os::unix::fs::OpenOptionsExt,
        sync::{
            OnceLock,
            mpsc::{SyncSender, sync_channel},
        },
    };

    type Sample = (u64, Event, u64);
    static TRACE: OnceLock<Option<SyncSender<Sample>>> = OnceLock::new();

    fn start() -> Option<SyncSender<Sample>> {
        let path = std::env::var_os("SKY_CUA_EFFECT_TRACE").filter(|p| !p.is_empty())?;
        let (sender, events) = sync_channel::<Sample>(1024);
        std::thread::Builder::new()
            .name("effect-trace".into())
            .spawn(move || {
                let Ok(mut file) = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .mode(0o600)
                    .open(path)
                else {
                    return;
                };
                for (call, event, ns) in events {
                    let mut line = serde_json::json!({
                        "v":1, "clock":"guest", "run":1, "call":call, "obs":0,
                        "step":call, "event":event, "ns":ns
                    })
                    .to_string();
                    line.push('\n');
                    if file.write_all(line.as_bytes()).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(sender)
    }

    pub fn record(call: u64, event: Event) {
        let Some(sender) = TRACE.get_or_init(start) else {
            return;
        };
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: the OS writes to a valid timespec. Use the fixture's clock.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } == 0 {
            let ns = time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64;
            // A missing marker invalidates the sample. Never wait for the writer.
            let _ = sender.try_send((call, event, ns));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn disabled_does_not_start_a_writer() {
            if std::env::var_os("SKY_CUA_EFFECT_TRACE").is_none() {
                record(0, Event::Queue);
                let start = std::time::Instant::now();
                for i in 0..1_000_000 {
                    record(std::hint::black_box(i), Event::Queue);
                }
                eprintln!("one million disabled markers in {:?}", start.elapsed());
                assert!(matches!(TRACE.get(), Some(None)));
            }
        }
    }
}
