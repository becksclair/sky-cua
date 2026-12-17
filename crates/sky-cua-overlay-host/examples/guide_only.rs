//! Guide-only example with NO execution grant (issue #180).
//!
//! Demonstrates teaching/pointing marks (`rectangle`, `arrow`, `label`, `halo`,
//! `point`, short `ink_stroke`, and a feedback-only `pending_decision` mark)
//! sent strictly to the overlay host's guidance surface. This example imports
//! no input backend, no Accessibility click/press API, and no daemon mutation
//! capability: a request to teach never authorizes a click.
//!
//! Usage:
//!   cargo run -p sky-cua-overlay-host --example guide_only
//!   cargo run -p sky-cua-overlay-host --example guide_only -- --socket /path/to/agent-cursor.sock

#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use anyhow::Context;
use anyhow::Result;
#[cfg(unix)]
use sky_cua_overlay_host::OverlayHostReply;
use sky_cua_overlay_host::{NoopOverlayBackend, OverlayHostMessage};
use sky_cua_platform::model::{
    GuidanceAnchor, GuidanceAuthority, GuidanceClearReason, GuidanceCommand,
    GuidanceInvalidationEvent, GuidanceMarkGeometry, GuidanceMarkSpec, GuidanceRect, GuidanceScope,
    GuidanceTargetRef, GuidanceTone, PendingDecisionOutcome, Point2,
};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let socket = match (args.next().as_deref(), args.next()) {
        (Some("--socket"), Some(path)) => Some(PathBuf::from(path)),
        (None, None) => None,
        _ => anyhow::bail!("usage: guide_only [--socket <overlay-host-socket>]"),
    };

    let session_id = "guide-only-demo";
    let generation = 1;
    let commands = guide_only_script(session_id, generation);

    let mut local_noop = NoopOverlayBackend::with_reason("guide_only dry-run (no socket provided)");
    for (step, cmd) in commands.into_iter().enumerate() {
        let message = OverlayHostMessage::guidance_command(cmd);
        let reply = match &socket {
            #[cfg(unix)]
            Some(path) => send_unix(path, &message)?,
            #[cfg(not(unix))]
            Some(_) => anyhow::bail!("Unix socket transport requires a Unix host"),
            None => local_noop.handle_message(message),
        };
        let active = reply
            .guidance_status
            .as_ref()
            .map_or(0, |s| s.active_mark_count);
        let pending = reply
            .guidance_status
            .as_ref()
            .map_or(0, |s| s.pending_decision_count);
        println!(
            "step={step} ok={} active_marks={active} pending_decisions={pending} diagnostics={}",
            reply.ok,
            reply.diagnostics.len()
        );
    }

    Ok(())
}

fn guide_only_script(session_id: &str, generation: u64) -> Vec<GuidanceCommand> {
    let scope = GuidanceScope {
        session_id: session_id.to_string(),
        generation,
        target: GuidanceTargetRef::default(),
        screen_id: None,
    };

    let make = |id: &str, geometry: GuidanceMarkGeometry, tone: GuidanceTone| GuidanceMarkSpec {
        id: id.to_string(),
        scope: scope.clone(),
        anchor: GuidanceAnchor::DesktopLogical,
        geometry,
        tone,
        ttl_ms: Some(10_000),
        reduced_motion: Some(false),
        require_capture_exclusion: false,
        authority: GuidanceAuthority::GuideOnly,
    };

    vec![
        // 1. Highlight the target control with a rectangle + directional arrow + inert label.
        GuidanceCommand::UpsertMark {
            mark: Box::new(make(
                "guide-rect",
                GuidanceMarkGeometry::Rectangle {
                    bounds: GuidanceRect {
                        x: 320.0,
                        y: 220.0,
                        width: 140.0,
                        height: 44.0,
                    },
                    corner_radius_px: Some(8.0),
                },
                GuidanceTone::Guide,
            )),
        },
        GuidanceCommand::UpsertMark {
            mark: Box::new(make(
                "guide-arrow",
                GuidanceMarkGeometry::Arrow {
                    from: Point2 { x: 240.0, y: 180.0 },
                    to: Point2 { x: 318.0, y: 236.0 },
                },
                GuidanceTone::Guide,
            )),
        },
        GuidanceCommand::UpsertMark {
            mark: Box::new(make(
                "guide-label",
                GuidanceMarkGeometry::Label {
                    position: Point2 { x: 180.0, y: 148.0 },
                    text: "Click Export when ready".to_string(),
                },
                GuidanceTone::Guide,
            )),
        },
        // 2. Show a feedback-only pending-decision target mark (never authorizes execution).
        GuidanceCommand::UpsertMark {
            mark: Box::new(GuidanceMarkSpec {
                authority: GuidanceAuthority::PendingDecisionFeedbackOnly,
                ..make(
                    "pending-export",
                    GuidanceMarkGeometry::PendingDecision {
                        bounds: GuidanceRect {
                            x: 320.0,
                            y: 220.0,
                            width: 140.0,
                            height: 44.0,
                        },
                        decision_id: "approval-1".to_string(),
                        action_hint: Some("Awaiting approval".to_string()),
                    },
                    GuidanceTone::PendingDecision,
                )
            }),
        },
        // 3. Remove the pending mark immediately when the decision is refused.
        GuidanceCommand::Invalidate {
            event: GuidanceInvalidationEvent::DecisionResolved {
                session_id: session_id.to_string(),
                decision_id: "approval-1".to_string(),
                outcome: PendingDecisionOutcome::Refused,
            },
        },
        // 4. Cleanly clear all remaining marks for this guide-only session.
        GuidanceCommand::ClearSession {
            session_id: session_id.to_string(),
            generation: Some(generation),
            reason: GuidanceClearReason::ExplicitClear,
        },
    ]
}

#[cfg(unix)]
fn send_unix(path: &PathBuf, message: &OverlayHostMessage) -> Result<OverlayHostReply> {
    let mut stream = UnixStream::connect(path)
        .with_context(|| format!("connect to overlay host socket {}", path.display()))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let line = serde_json::to_string(message)?;
    stream.write_all(line.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    let mut reader = BufReader::new(stream);
    let mut response = String::new();
    reader.read_line(&mut response)?;
    Ok(serde_json::from_str(&response)?)
}
