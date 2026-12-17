//! Comprehensive unit, presentation-validation, and offscreen WGPU renderer
//! tests for guided pointing and persistent annotations (issue #180).

use std::collections::HashMap;
use std::time::Instant;

use sky_cua_platform::model::{
    ActionName, AgentCursorPoint, AgentCursorState, AgentOverlayGestureEvent,
    AgentOverlayGestureKind, CoordinateSpace, GUIDANCE_MAX_MARKS, GUIDANCE_MAX_STROKE_POINTS,
    GUIDANCE_MAX_TEXT_BYTES, GUIDANCE_MAX_UPDATES_PER_SEC, GuidanceAnchor, GuidanceAuthority,
    GuidanceClearReason, GuidanceCommand, GuidanceInvalidationEvent, GuidanceMarkGeometry,
    GuidanceMarkSpec, GuidanceRect, GuidanceScope, GuidanceTargetObservation, GuidanceTargetRef,
    GuidanceTone, PendingDecisionOutcome, Point2,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use sky_cua_platform::model::{GuidanceCoordinateUnit, GuidancePixelTransform};

use super::store::{GuidanceStore, PresentationEnv, ScreenDescriptor, TargetLiveState};
use crate::{
    NoopOverlayBackend, OVERLAY_HOST_PROTOCOL_VERSION, OverlayHostMessage, OverlayHostMessageKind,
};

fn base_scope(session: &str, generation: u64, window_id: Option<&str>) -> GuidanceScope {
    GuidanceScope {
        session_id: session.to_string(),
        generation,
        target: GuidanceTargetRef {
            window_id: window_id.map(str::to_string),
            control_id: None,
            target_revision: None,
            owner_pid: None,
        },
        screen_id: None,
    }
}

fn mark_spec(
    id: &str,
    session: &str,
    generation: u64,
    geometry: GuidanceMarkGeometry,
) -> GuidanceMarkSpec {
    GuidanceMarkSpec {
        id: id.to_string(),
        scope: base_scope(session, generation, None),
        anchor: GuidanceAnchor::DesktopLogical,
        geometry,
        tone: GuidanceTone::Guide,
        ttl_ms: Some(5_000),
        reduced_motion: None,
        require_capture_exclusion: false,
        authority: GuidanceAuthority::GuideOnly,
    }
}

fn default_env() -> PresentationEnv {
    PresentationEnv {
        capture_exclusion_proven: true,
        safe_capture_barrier: true,
        screen_locked: false,
        screens: vec![ScreenDescriptor {
            screen_id: "display-1".to_string(),
            origin_x: 0.0,
            origin_y: 0.0,
            width: 1440.0,
            height: 900.0,
        }],
        live_targets: HashMap::new(),
    }
}

#[test]
fn all_typed_marks_create_replace_expire_and_clear_by_scoped_id() {
    let mut store = GuidanceStore::new();
    let now = Instant::now();
    let t0 = 10_000_u64;

    let specs = vec![
        mark_spec(
            "m-point",
            "sess-1",
            1,
            GuidanceMarkGeometry::Point {
                position: Point2 { x: 40.0, y: 50.0 },
                radius_px: Some(8.0),
            },
        ),
        mark_spec(
            "m-halo",
            "sess-1",
            1,
            GuidanceMarkGeometry::Halo {
                center: Point2 { x: 100.0, y: 120.0 },
                radius_px: 24.0,
            },
        ),
        mark_spec(
            "m-rect",
            "sess-1",
            1,
            GuidanceMarkGeometry::Rectangle {
                bounds: GuidanceRect {
                    x: 150.0,
                    y: 40.0,
                    width: 80.0,
                    height: 36.0,
                },
                corner_radius_px: Some(6.0),
            },
        ),
        mark_spec(
            "m-arrow",
            "sess-1",
            1,
            GuidanceMarkGeometry::Arrow {
                from: Point2 { x: 20.0, y: 20.0 },
                to: Point2 { x: 120.0, y: 80.0 },
            },
        ),
        mark_spec(
            "m-label",
            "sess-1",
            1,
            GuidanceMarkGeometry::Label {
                position: Point2 { x: 10.0, y: 180.0 },
                text: "Click Save".to_string(),
            },
        ),
        mark_spec(
            "m-ink",
            "sess-1",
            1,
            GuidanceMarkGeometry::InkStroke {
                points: vec![
                    Point2 { x: 20.0, y: 200.0 },
                    Point2 { x: 60.0, y: 210.0 },
                    Point2 { x: 110.0, y: 230.0 },
                ],
                width_px: Some(4.0),
            },
        ),
        mark_spec(
            "m-pending",
            "sess-1",
            1,
            GuidanceMarkGeometry::PendingDecision {
                bounds: GuidanceRect {
                    x: 200.0,
                    y: 120.0,
                    width: 90.0,
                    height: 40.0,
                },
                decision_id: "dec-1".to_string(),
                action_hint: Some("Approve Send".to_string()),
            },
        ),
    ];

    for spec in specs {
        let out = store.apply(
            GuidanceCommand::UpsertMark {
                mark: Box::new(spec),
            },
            t0,
            now,
        );
        assert!(out.ok && out.changed);
    }
    let status = store.status();
    assert_eq!(status.active_mark_count, 7);
    assert_eq!(status.pending_decision_count, 1);
    assert_eq!(status.counters.created, 7);

    // Replace existing mark by scoped ID.
    let mut replacement = mark_spec(
        "m-point",
        "sess-1",
        1,
        GuidanceMarkGeometry::Point {
            position: Point2 { x: 88.0, y: 99.0 },
            radius_px: Some(10.0),
        },
    );
    replacement.ttl_ms = Some(500);
    let out = store.apply(
        GuidanceCommand::UpsertMark {
            mark: Box::new(replacement),
        },
        t0 + 10,
        now,
    );
    assert!(out.ok && out.changed);
    assert_eq!(store.status().counters.replaced, 1);
    assert_eq!(store.status().active_mark_count, 7);

    // Expire only `m-point` (500ms TTL).
    let expired = store.expire(t0 + 600, now);
    assert_eq!(expired, 1);
    assert_eq!(store.status().active_mark_count, 6);

    // Remove one mark explicitly by scoped ID.
    let removed = store.apply(
        GuidanceCommand::RemoveMark {
            session_id: "sess-1".to_string(),
            generation: 1,
            mark_id: "m-halo".to_string(),
            reason: GuidanceClearReason::ExplicitClear,
        },
        t0 + 610,
        now,
    );
    assert!(removed.ok && removed.changed);
    assert_eq!(store.status().active_mark_count, 5);

    // Clear session removes all remaining marks for sess-1.
    let cleared = store.apply(
        GuidanceCommand::ClearSession {
            session_id: "sess-1".to_string(),
            generation: None,
            reason: GuidanceClearReason::ExplicitClear,
        },
        t0 + 620,
        now,
    );
    assert!(cleared.ok && cleared.changed);
    assert_eq!(store.status().active_mark_count, 0);
}

#[test]
fn cross_session_isolation_refuses_foreign_update_remove_and_clear() {
    let mut store = GuidanceStore::new();
    let now = Instant::now();
    let t0 = 1_000;

    let a_mark = mark_spec(
        "shared-id",
        "session-A",
        2,
        GuidanceMarkGeometry::Halo {
            center: Point2 { x: 100.0, y: 100.0 },
            radius_px: 20.0,
        },
    );
    assert!(
        store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(a_mark)
                },
                t0,
                now
            )
            .ok
    );

    // Foreign session attempt to overwrite `shared-id` is refused.
    let b_overwrite = mark_spec(
        "shared-id",
        "session-B",
        1,
        GuidanceMarkGeometry::Point {
            position: Point2 { x: 5.0, y: 5.0 },
            radius_px: None,
        },
    );
    let out = store.apply(
        GuidanceCommand::UpsertMark {
            mark: Box::new(b_overwrite),
        },
        t0 + 10,
        now,
    );
    assert!(!out.ok);
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.code == "GuidanceForeignSessionRejected")
    );

    // Foreign session attempt to remove `shared-id` is refused.
    let out = store.apply(
        GuidanceCommand::RemoveMark {
            session_id: "session-B".to_string(),
            generation: 99,
            mark_id: "shared-id".to_string(),
            reason: GuidanceClearReason::ExplicitClear,
        },
        t0 + 20,
        now,
    );
    assert!(!out.ok);
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.code == "GuidanceForeignSessionRejected")
    );

    // Foreign session ClearSession leaves session-A untouched.
    let out = store.apply(
        GuidanceCommand::ClearSession {
            session_id: "session-B".to_string(),
            generation: None,
            reason: GuidanceClearReason::ExplicitClear,
        },
        t0 + 30,
        now,
    );
    assert!(out.ok && !out.changed);
    assert_eq!(store.status().active_mark_count, 1);
    assert_eq!(store.status().counters.rejected_foreign_session, 2);

    // Older generation from session-A is also rejected.
    let stale_remove = store.apply(
        GuidanceCommand::RemoveMark {
            session_id: "session-A".to_string(),
            generation: 1,
            mark_id: "shared-id".to_string(),
            reason: GuidanceClearReason::ExplicitClear,
        },
        t0 + 40,
        now,
    );
    assert!(!stale_remove.ok);
    assert_eq!(store.status().counters.rejected_stale_generation, 1);
    assert_eq!(store.status().active_mark_count, 1);
}

#[test]
fn pending_decision_mark_is_feedback_only_and_removed_on_every_terminal_trigger() {
    for trigger in [
        PendingDecisionOutcome::Refused,
        PendingDecisionOutcome::Stopped,
        PendingDecisionOutcome::Superseded,
        PendingDecisionOutcome::TargetStale,
    ] {
        let mut store = GuidanceStore::new();
        let now = Instant::now();
        let mut spec = mark_spec(
            "dec-mark",
            "sess-op",
            1,
            GuidanceMarkGeometry::PendingDecision {
                bounds: GuidanceRect {
                    x: 40.0,
                    y: 40.0,
                    width: 120.0,
                    height: 36.0,
                },
                decision_id: "dec-42".to_string(),
                action_hint: Some("Press Delete".to_string()),
            },
        );
        // Even if caller passes GuideOnly / Guide, store enforces PendingDecisionFeedbackOnly & tone.
        spec.authority = GuidanceAuthority::GuideOnly;
        spec.tone = GuidanceTone::Guide;

        assert!(
            store
                .apply(
                    GuidanceCommand::UpsertMark {
                        mark: Box::new(spec)
                    },
                    1_000,
                    now
                )
                .ok
        );
        let status = store.status();
        assert_eq!(status.pending_decision_count, 1);
        assert_eq!(
            status.marks[0].authority,
            GuidanceAuthority::PendingDecisionFeedbackOnly
        );

        // Foreign session cannot resolve session-op's pending decision.
        let foreign_out = store.apply(
            GuidanceCommand::Invalidate {
                event: GuidanceInvalidationEvent::DecisionResolved {
                    session_id: "other-session".to_string(),
                    decision_id: "dec-42".to_string(),
                    outcome: trigger,
                },
            },
            1_050,
            now,
        );
        assert!(!foreign_out.ok);
        assert!(
            foreign_out
                .diagnostics
                .iter()
                .any(|d| d.code == "GuidanceForeignSessionRejected")
        );
        assert_eq!(store.status().counters.rejected_foreign_session, 1);
        assert_eq!(store.status().pending_decision_count, 1);

        // Owning session resolves with trigger -> removed immediately.
        let out = store.apply(
            GuidanceCommand::Invalidate {
                event: GuidanceInvalidationEvent::DecisionResolved {
                    session_id: "sess-op".to_string(),
                    decision_id: "dec-42".to_string(),
                    outcome: trigger,
                },
            },
            1_100,
            now,
        );
        assert!(out.ok && out.changed);
        assert_eq!(store.status().pending_decision_count, 0);
        assert_eq!(store.status().active_mark_count, 0);
    }
}

#[test]
fn target_relative_reanchors_on_proved_move_and_invalidates_on_stale_owner_space_lock_ambiguity() {
    let mut store = GuidanceStore::new();
    let now = Instant::now();
    let env = default_env();

    // Register initial observation for window 77, control "btn-ok", owner PID 500, rev 3.
    let obs = GuidanceTargetObservation {
        window_id: "77".to_string(),
        control_id: Some("btn-ok".to_string()),
        owner_pid: Some(500),
        target_revision: Some(3),
        screen_id: Some("display-1".to_string()),
        bounds: Some(GuidanceRect {
            x: 100.0,
            y: 200.0,
            width: 80.0,
            height: 30.0,
        }),
        on_active_space: true,
        ambiguous: false,
        has_reliable_transform: true,
    };
    assert!(
        store
            .apply(
                GuidanceCommand::UpdateTarget {
                    observation: obs.clone()
                },
                1_000,
                now
            )
            .ok
    );

    let mut rel_mark = mark_spec(
        "rel-rect",
        "sess-1",
        1,
        GuidanceMarkGeometry::Rectangle {
            bounds: GuidanceRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            corner_radius_px: Some(4.0),
        },
    );
    rel_mark.scope.target = GuidanceTargetRef {
        window_id: Some("77".to_string()),
        control_id: Some("btn-ok".to_string()),
        target_revision: Some(3),
        owner_pid: Some(500),
    };
    rel_mark.scope.screen_id = Some("display-1".to_string());
    rel_mark.anchor = GuidanceAnchor::TargetRelative { normalized: true };
    assert!(
        store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(rel_mark.clone())
                },
                1_010,
                now
            )
            .ok
    );

    // Move target window with proved current revision & reliable transform -> re-anchors!
    let mut moved_obs = obs.clone();
    moved_obs.bounds = Some(GuidanceRect {
        x: 350.0,
        y: 420.0,
        width: 100.0,
        height: 40.0,
    });
    assert!(
        store
            .apply(
                GuidanceCommand::UpdateTarget {
                    observation: moved_obs.clone()
                },
                1_020,
                now
            )
            .ok
    );
    let frame = store.resolve_frame(&env, 1_030, now);
    assert_eq!(frame.marks.len(), 1);
    assert_eq!(frame.stacking_window_id.as_deref(), Some("77"));
    assert_eq!(
        frame.marks[0].geometry,
        super::ResolvedMarkGeometry::Rectangle {
            bounds: GuidanceRect {
                x: 350.0,
                y: 420.0,
                width: 100.0,
                height: 40.0,
            },
            corner_radius_px: 4.0,
        }
    );

    // Owner PID changes (different app at same spot) -> mark immediately removed!
    let mut diff_app_env = env.clone();
    diff_app_env.live_targets.insert(
        "77".to_string(),
        TargetLiveState {
            present_on_screen: true,
            on_active_space: true,
            owner_pid: Some(999),
            bounds: moved_obs.bounds,
            screen_id: Some("display-1".to_string()),
            ambiguous: false,
        },
    );
    let frame = store.resolve_frame(&diff_app_env, 1_040, now);
    assert!(frame.is_empty());
    assert_eq!(store.status().active_mark_count, 0);

    // Re-add and verify DesktopLogical mark is removed when window moves without transform.
    let mut fixed_mark = rel_mark.clone();
    fixed_mark.id = "fixed-rect".to_string();
    fixed_mark.anchor = GuidanceAnchor::DesktopLogical;
    fixed_mark.geometry = GuidanceMarkGeometry::Rectangle {
        bounds: GuidanceRect {
            x: 350.0,
            y: 420.0,
            width: 100.0,
            height: 40.0,
        },
        corner_radius_px: None,
    };
    assert!(
        store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(fixed_mark)
                },
                1_050,
                now
            )
            .ok
    );
    let mut moved_again = moved_obs.clone();
    moved_again.bounds = Some(GuidanceRect {
        x: 500.0,
        y: 420.0,
        width: 100.0,
        height: 40.0,
    });
    assert!(
        store
            .apply(
                GuidanceCommand::UpdateTarget {
                    observation: moved_again
                },
                1_060,
                now
            )
            .ok
    );
    assert!(store.resolve_frame(&env, 1_070, now).is_empty());

    // Inactive Space, ambiguity, lock, disconnect, permission loss all remove marks.
    for event in [
        GuidanceInvalidationEvent::SpaceBecameInactive {
            screen_id: Some("display-1".to_string()),
        },
        GuidanceInvalidationEvent::TargetAmbiguous {
            window_id: "77".to_string(),
        },
        GuidanceInvalidationEvent::TargetDisappeared {
            window_id: "77".to_string(),
            control_id: None,
        },
        GuidanceInvalidationEvent::SessionDisconnected {
            session_id: "sess-1".to_string(),
        },
        GuidanceInvalidationEvent::ScreenLocked,
    ] {
        let mut s = GuidanceStore::new();
        assert!(
            s.apply(
                GuidanceCommand::UpdateTarget {
                    observation: obs.clone()
                },
                2_000,
                now
            )
            .ok
        );
        assert!(
            s.apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(rel_mark.clone())
                },
                2_010,
                now
            )
            .ok
        );
        assert_eq!(s.status().active_mark_count, 1);
        assert!(
            s.apply(GuidanceCommand::Invalidate { event }, 2_020, now)
                .ok
        );
        assert_eq!(s.status().active_mark_count, 0);
    }

    // Permission loss clears existing marks and blocks future upserts.
    let mut perm_store = GuidanceStore::new();
    assert!(
        perm_store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(mark_spec(
                        "p1",
                        "s1",
                        1,
                        GuidanceMarkGeometry::Point {
                            position: Point2 { x: 10.0, y: 10.0 },
                            radius_px: None
                        }
                    ))
                },
                3_000,
                now
            )
            .ok
    );
    assert!(
        perm_store
            .apply(
                GuidanceCommand::Invalidate {
                    event: GuidanceInvalidationEvent::PermissionLost
                },
                3_010,
                now
            )
            .ok
    );
    assert_eq!(perm_store.status().active_mark_count, 0);
    assert!(
        !perm_store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(mark_spec(
                        "p2",
                        "s1",
                        1,
                        GuidanceMarkGeometry::Point {
                            position: Point2 { x: 10.0, y: 10.0 },
                            radius_px: None
                        }
                    ))
                },
                3_020,
                now
            )
            .ok
    );
}

#[test]
fn bounds_rate_limit_text_stroke_and_capture_exclusion_fallback_are_enforced() {
    let mut store = GuidanceStore::new();
    let now = Instant::now();

    // Oversized text rejected.
    let bad_text = mark_spec(
        "bad-text",
        "s1",
        1,
        GuidanceMarkGeometry::Label {
            position: Point2 { x: 10.0, y: 10.0 },
            text: "x".repeat(GUIDANCE_MAX_TEXT_BYTES + 1),
        },
    );
    assert!(
        !store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(bad_text)
                },
                100,
                now
            )
            .ok
    );

    // Oversized ink stroke rejected.
    let bad_stroke = mark_spec(
        "bad-stroke",
        "s1",
        1,
        GuidanceMarkGeometry::InkStroke {
            points: (0..=GUIDANCE_MAX_STROKE_POINTS)
                .map(|i| Point2 {
                    x: i as f64,
                    y: i as f64,
                })
                .collect(),
            width_px: None,
        },
    );
    assert!(
        !store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(bad_stroke)
                },
                100,
                now
            )
            .ok
    );

    // Rate limit enforced per session while ClearAll/RemoveMark stay unthrottled.
    for i in 0..GUIDANCE_MAX_UPDATES_PER_SEC {
        let m = mark_spec(
            "rate-mark",
            "s-rate",
            1,
            GuidanceMarkGeometry::Point {
                position: Point2 {
                    x: f64::from(i),
                    y: 20.0,
                },
                radius_px: None,
            },
        );
        assert!(
            store
                .apply(
                    GuidanceCommand::UpsertMark { mark: Box::new(m) },
                    1_000 + u64::from(i),
                    now
                )
                .ok
        );
    }
    let throttled = store.apply(
        GuidanceCommand::UpsertMark {
            mark: Box::new(mark_spec(
                "rate-mark",
                "s-rate",
                1,
                GuidanceMarkGeometry::Point {
                    position: Point2 { x: 99.0, y: 20.0 },
                    radius_px: None,
                },
            )),
        },
        1_500,
        now,
    );
    assert!(!throttled.ok);
    assert!(
        throttled
            .diagnostics
            .iter()
            .any(|d| d.code == "GuidanceRateLimited")
    );
    // Clear MUST still succeed immediately even while rate-limited.
    assert!(
        store
            .apply(
                GuidanceCommand::ClearSession {
                    session_id: "s-rate".to_string(),
                    generation: None,
                    reason: GuidanceClearReason::Stopped,
                },
                1_501,
                now,
            )
            .ok
    );

    // Mark count bound (`GUIDANCE_MAX_MARKS`) enforced across sessions.
    let mut cap_store = GuidanceStore::new();
    for i in 0..GUIDANCE_MAX_MARKS {
        let sess = format!("s-{}", i / 10);
        let m = mark_spec(
            &format!("m-{i}"),
            &sess,
            1,
            GuidanceMarkGeometry::Point {
                position: Point2 {
                    x: i as f64,
                    y: 10.0,
                },
                radius_px: None,
            },
        );
        assert!(
            cap_store
                .apply(
                    GuidanceCommand::UpsertMark { mark: Box::new(m) },
                    2_000,
                    now
                )
                .ok
        );
    }
    let overflow = cap_store.apply(
        GuidanceCommand::UpsertMark {
            mark: Box::new(mark_spec(
                "m-overflow",
                "s-extra",
                1,
                GuidanceMarkGeometry::Point {
                    position: Point2 { x: 5.0, y: 5.0 },
                    radius_px: None,
                },
            )),
        },
        2_001,
        now,
    );
    assert!(!overflow.ok);
    assert!(
        overflow
            .diagnostics
            .iter()
            .any(|d| d.code == "GuidanceMarkLimitReached")
    );

    // Capture-exclusion fallback hides marks requiring #132 exclusion on unverified OS.
    let mut excl_store = GuidanceStore::new();
    let mut strict = mark_spec(
        "strict-1",
        "s1",
        1,
        GuidanceMarkGeometry::Point {
            position: Point2 { x: 50.0, y: 50.0 },
            radius_px: None,
        },
    );
    strict.require_capture_exclusion = true;
    assert!(
        excl_store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(strict)
                },
                3_000,
                now
            )
            .ok
    );
    let mut older_os_env = default_env();
    older_os_env.capture_exclusion_proven = false;
    assert!(
        excl_store
            .resolve_frame(&older_os_env, 3_010, now)
            .is_empty()
    );
    assert_eq!(excl_store.status().counters.hidden_on_capture_fallback, 1);

    // Capture barrier (`set_capture_hidden(true)`) hides ALL marks regardless of flag.
    let verified_env = default_env();
    assert_eq!(
        excl_store
            .resolve_frame(&verified_env, 3_020, now)
            .marks
            .len(),
        1
    );
    excl_store.set_capture_hidden(true, now);
    assert!(
        excl_store
            .resolve_frame(&verified_env, 3_030, now)
            .is_empty()
    );
    excl_store.set_capture_hidden(false, now);
    assert_eq!(
        excl_store
            .resolve_frame(&verified_env, 3_040, now)
            .marks
            .len(),
        1
    );
}

#[test]
fn ordinary_click_pulses_remain_independent_from_durable_guidance_marks() {
    let mut backend = NoopOverlayBackend::default();
    let mark = mark_spec(
        "guide-1",
        "sess-teach",
        1,
        GuidanceMarkGeometry::Label {
            position: Point2 { x: 50.0, y: 50.0 },
            text: "Step 1: Open Settings".to_string(),
        },
    );
    let reply = backend.handle_message(OverlayHostMessage::guidance_command(
        GuidanceCommand::UpsertMark {
            mark: Box::new(mark),
        },
    ));
    assert!(reply.ok);
    assert_eq!(reply.guidance_status.as_ref().unwrap().active_mark_count, 1);
    assert!(reply.state.is_none());

    // Ordinary click pulse arrives on cursor plane: must NOT touch durable guidance mark.
    let click_reply = backend.handle_message(OverlayHostMessage {
        version: OVERLAY_HOST_PROTOCOL_VERSION,
        kind: OverlayHostMessageKind::AnimateGesture,
        state: None,
        gesture: Some(AgentOverlayGestureEvent {
            event_id: "click-1".to_string(),
            sequence: 1,
            kind: AgentOverlayGestureKind::Tap,
            coordinate_space: CoordinateSpace::DesktopLogical,
            mapping_id: None,
            points: vec![Point2 { x: 100.0, y: 100.0 }],
            duration_ms: 250,
            source_action: Some(ActionName::Click),
        }),
        sequence: None,
        reason: None,
        arrival_wait: None,
        guidance: None,
    });
    assert!(click_reply.ok);
    assert_eq!(
        click_reply
            .guidance_status
            .as_ref()
            .unwrap()
            .active_mark_count,
        1
    );

    // Set cursor, then clear guidance: cursor state must remain untouched.
    let cursor_reply = backend.handle_message(OverlayHostMessage {
        version: OVERLAY_HOST_PROTOCOL_VERSION,
        kind: OverlayHostMessageKind::SetCursor,
        state: Some(AgentCursorState {
            visible: true,
            sequence: 1,
            model_point: None,
            native_point: Some(AgentCursorPoint {
                x: 200.0,
                y: 200.0,
                coordinate_space: CoordinateSpace::DesktopLogical,
                mapping_id: None,
            }),
            snapshot_id: None,
            window_handle: None,
            source_action: None,
            updated_at_ms: 10,
        }),
        gesture: None,
        sequence: None,
        reason: None,
        arrival_wait: None,
        guidance: None,
    });
    assert!(cursor_reply.state.as_ref().unwrap().visible);

    let cleared = backend.handle_message(OverlayHostMessage::guidance_command(
        GuidanceCommand::ClearAll {
            reason: GuidanceClearReason::ExplicitClear,
        },
    ));
    assert!(cleared.ok);
    assert_eq!(cleared.guidance_status.unwrap().active_mark_count, 0);
    assert!(cleared.state.unwrap().visible);
}

#[test]
fn polled_screen_lock_clears_marks_unlock_allows_new_marks_without_resurrecting_old() {
    let mut store = GuidanceStore::new();
    let now = Instant::now();
    let mut env = default_env();

    let old_mark = mark_spec(
        "old-before-lock",
        "sess-lock",
        1,
        GuidanceMarkGeometry::Point {
            position: Point2 { x: 40.0, y: 40.0 },
            radius_px: Some(8.0),
        },
    );
    assert!(
        store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(old_mark)
                },
                1_000,
                now
            )
            .ok
    );
    assert_eq!(store.resolve_frame(&env, 1_010, now).marks.len(), 1);

    // Polled CGSSessionScreenIsLocked == true clears existing marks.
    env.screen_locked = true;
    assert!(store.resolve_frame(&env, 1_020, now).is_empty());
    assert_eq!(store.status().active_mark_count, 0);

    // Unlocking must clear polled lock state, allow new marks, and never resurrect old marks.
    env.screen_locked = false;
    assert!(store.resolve_frame(&env, 1_030, now).is_empty());
    assert_eq!(store.status().active_mark_count, 0);

    let new_mark = mark_spec(
        "new-after-unlock",
        "sess-lock",
        1,
        GuidanceMarkGeometry::Point {
            position: Point2 { x: 80.0, y: 90.0 },
            radius_px: Some(8.0),
        },
    );
    assert!(
        store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(new_mark)
                },
                1_040,
                now
            )
            .ok
    );
    let resolved = store.resolve_frame(&env, 1_050, now);
    assert_eq!(resolved.marks.len(), 1);
    assert_eq!(resolved.marks[0].id, "new-after-unlock");
}

#[test]
fn control_scoped_target_relative_never_falls_back_to_whole_window_or_skips_revision_check() {
    let mut store = GuidanceStore::new();
    let now = Instant::now();
    let mut env = default_env();

    let whole_window_bounds = GuidanceRect {
        x: 0.0,
        y: 0.0,
        width: 1200.0,
        height: 800.0,
    };
    let control_bounds = GuidanceRect {
        x: 240.0,
        y: 180.0,
        width: 96.0,
        height: 32.0,
    };

    // Live window server knows whole-window bounds, and store only has a window-level observation.
    env.live_targets.insert(
        "99".to_string(),
        TargetLiveState {
            present_on_screen: true,
            on_active_space: true,
            owner_pid: Some(420),
            bounds: Some(whole_window_bounds),
            screen_id: Some("display-1".to_string()),
            ambiguous: false,
        },
    );
    assert!(
        store
            .apply(
                GuidanceCommand::UpdateTarget {
                    observation: GuidanceTargetObservation {
                        window_id: "99".to_string(),
                        control_id: None,
                        owner_pid: Some(420),
                        target_revision: Some(5),
                        screen_id: Some("display-1".to_string()),
                        bounds: Some(whole_window_bounds),
                        on_active_space: true,
                        ambiguous: false,
                        has_reliable_transform: true,
                    },
                },
                1_000,
                now,
            )
            .ok
    );

    // 1. Control-scoped TargetRelative mark MUST NOT fall back to whole-window bounds.
    let mut ctrl_mark = mark_spec(
        "ctrl-rect",
        "sess-ctrl",
        1,
        GuidanceMarkGeometry::Rectangle {
            bounds: GuidanceRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            corner_radius_px: Some(4.0),
        },
    );
    ctrl_mark.scope.target = GuidanceTargetRef {
        window_id: Some("99".to_string()),
        control_id: Some("btn-submit".to_string()),
        target_revision: Some(5),
        owner_pid: Some(420),
    };
    ctrl_mark.anchor = GuidanceAnchor::TargetRelative { normalized: true };
    assert!(
        store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(ctrl_mark)
                },
                1_010,
                now
            )
            .ok
    );
    let hidden_frame = store.resolve_frame(&env, 1_020, now);
    assert!(
        hidden_frame.is_empty(),
        "control-scoped mark must hide instead of stretching to whole-window bounds"
    );
    assert_eq!(
        store.unique_target_window_id(),
        None,
        "hidden marks must not steer stacking"
    );

    // 2. Window-scoped mark with target_revision on a window with ONLY live.bounds (no obs) MUST hide.
    env.live_targets.insert(
        "100".to_string(),
        TargetLiveState {
            present_on_screen: true,
            on_active_space: true,
            owner_pid: Some(420),
            bounds: Some(whole_window_bounds),
            screen_id: Some("display-1".to_string()),
            ambiguous: false,
        },
    );
    let mut rev_mark = mark_spec(
        "rev-only",
        "sess-ctrl",
        1,
        GuidanceMarkGeometry::Rectangle {
            bounds: GuidanceRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            corner_radius_px: None,
        },
    );
    rev_mark.scope.target = GuidanceTargetRef {
        window_id: Some("100".to_string()),
        control_id: None,
        target_revision: Some(7),
        owner_pid: Some(420),
    };
    rev_mark.anchor = GuidanceAnchor::TargetRelative { normalized: true };
    assert!(
        store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(rev_mark)
                },
                1_025,
                now
            )
            .ok
    );
    assert!(
        store.resolve_frame(&env, 1_030, now).is_empty(),
        "mark requiring target_revision must not accept unverified live.bounds"
    );

    // 3. Once the exact control observation arrives with matching revision, ctrl-rect resolves to control_bounds.
    assert!(
        store
            .apply(
                GuidanceCommand::UpdateTarget {
                    observation: GuidanceTargetObservation {
                        window_id: "99".to_string(),
                        control_id: Some("btn-submit".to_string()),
                        owner_pid: Some(420),
                        target_revision: Some(5),
                        screen_id: Some("display-1".to_string()),
                        bounds: Some(control_bounds),
                        on_active_space: true,
                        ambiguous: false,
                        has_reliable_transform: true,
                    },
                },
                1_035,
                now,
            )
            .ok
    );
    let frame = store.resolve_frame(&env, 1_040, now);
    assert_eq!(frame.marks.len(), 1);
    assert_eq!(frame.marks[0].id, "ctrl-rect");
    assert_eq!(
        frame.marks[0].geometry,
        super::ResolvedMarkGeometry::Rectangle {
            bounds: control_bounds,
            corner_radius_px: 4.0,
        }
    );
}

#[test]
fn rejected_generation_bumping_upsert_leaves_generation_and_existing_marks_intact() {
    use sky_cua_platform::model::GUIDANCE_MAX_PAINT_COST_UNITS;

    let mut store = GuidanceStore::new();
    let now = Instant::now();

    // Session A has an active mark at generation 1.
    assert!(
        store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(mark_spec(
                        "a-gen1",
                        "sess-A",
                        1,
                        GuidanceMarkGeometry::Point {
                            position: Point2 { x: 20.0, y: 20.0 },
                            radius_px: Some(6.0),
                        },
                    )),
                },
                1_000,
                now,
            )
            .ok
    );

    // Fill the remaining paint-cost budget with max-length ink strokes from other sessions
    // so adding one more 32-point ink stroke exceeds GUIDANCE_MAX_PAINT_COST_UNITS even
    // after `a-gen1` would be superseded.
    let a_gen1_cost = store.status().paint_cost_units;
    let stroke_points: Vec<Point2> = (0..GUIDANCE_MAX_STROKE_POINTS)
        .map(|i| Point2 {
            x: 10.0 + i as f64 * 2.0,
            y: 50.0,
        })
        .collect();
    let mut filler_idx = 0_usize;
    let mut stroke_cost = 0_u32;
    loop {
        let current_cost = store.status().paint_cost_units;
        if stroke_cost > 0 && current_cost + stroke_cost > GUIDANCE_MAX_PAINT_COST_UNITS {
            break;
        }
        let mut s = mark_spec(
            &format!("fill-{filler_idx}"),
            &format!("sess-fill-{filler_idx}"),
            1,
            GuidanceMarkGeometry::InkStroke {
                points: stroke_points.clone(),
                width_px: Some(3.0),
            },
        );
        s.ttl_ms = Some(10_000);
        let out = store.apply(
            GuidanceCommand::UpsertMark { mark: Box::new(s) },
            1_010,
            now,
        );
        assert!(out.ok);
        if stroke_cost == 0 {
            stroke_cost = store.status().paint_cost_units - current_cost;
        }
        filler_idx += 1;
    }
    while store.status().paint_cost_units - a_gen1_cost + stroke_cost
        <= GUIDANCE_MAX_PAINT_COST_UNITS
    {
        let p = mark_spec(
            &format!("pad-{filler_idx}"),
            &format!("sess-pad-{filler_idx}"),
            1,
            GuidanceMarkGeometry::Point {
                position: Point2 { x: 10.0, y: 10.0 },
                radius_px: Some(6.0),
            },
        );
        assert!(
            store
                .apply(
                    GuidanceCommand::UpsertMark { mark: Box::new(p) },
                    1_015,
                    now
                )
                .ok
        );
        filler_idx += 1;
    }

    let before_count = store.status().active_mark_count;

    // Session A attempts a generation-2 upsert that overflows the paint-cost budget.
    let overflow = store.apply(
        GuidanceCommand::UpsertMark {
            mark: Box::new(mark_spec(
                "a-gen2-heavy",
                "sess-A",
                2,
                GuidanceMarkGeometry::InkStroke {
                    points: stroke_points,
                    width_px: Some(3.0),
                },
            )),
        },
        1_020,
        now,
    );
    assert!(!overflow.ok);
    assert!(!overflow.changed);
    assert!(
        overflow
            .diagnostics
            .iter()
            .any(|d| d.code == "GuidancePaintBudgetExceeded")
    );
    // Existing generation-1 mark MUST remain intact and visible!
    assert_eq!(store.status().active_mark_count, before_count);
    assert!(store.status().marks.iter().any(|m| m.id == "a-gen1"));

    // Generation MUST NOT have advanced to 2: a generation-1 update on `a-gen1` still succeeds.
    let gen1_update = store.apply(
        GuidanceCommand::UpsertMark {
            mark: Box::new(mark_spec(
                "a-gen1",
                "sess-A",
                1,
                GuidanceMarkGeometry::Point {
                    position: Point2 { x: 30.0, y: 30.0 },
                    radius_px: Some(8.0),
                },
            )),
        },
        1_030,
        now,
    );
    assert!(gen1_update.ok && gen1_update.changed);
}

#[test]
fn json_deserialized_mark_defaults_require_capture_exclusion_true_and_fails_closed() {
    let raw = r#"{
        "id": "default-excl",
        "scope": {
            "session_id": "sess-json",
            "generation": 1,
            "target": {}
        },
        "anchor": { "mode": "desktop_logical" },
        "geometry": {
            "kind": "point",
            "position": { "x": 50.0, "y": 50.0 }
        }
    }"#;
    let spec: GuidanceMarkSpec = serde_json::from_str(raw).expect("deserialize GuidanceMarkSpec");
    assert!(
        spec.require_capture_exclusion,
        "require_capture_exclusion must default to true (fail-closed)"
    );

    let mut store = GuidanceStore::new();
    let now = Instant::now();
    assert!(
        store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(spec)
                },
                1_000,
                now
            )
            .ok
    );

    let mut unverified = default_env();
    unverified.capture_exclusion_proven = false;
    assert!(store.resolve_frame(&unverified, 1_010, now).is_empty());
    assert_eq!(store.status().counters.hidden_on_capture_fallback, 1);
}

#[test]
fn rejects_huge_f64_coords_and_zero_length_normalized_arrows() {
    let mut store = GuidanceStore::new();
    let now = Instant::now();

    // Huge f64 coordinate that would overflow f32 to INFINITY.
    let huge = mark_spec(
        "huge-coord",
        "sess-num",
        1,
        GuidanceMarkGeometry::Point {
            position: Point2 { x: 1.0e40, y: 10.0 },
            radius_px: Some(8.0),
        },
    );
    assert!(
        !store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(huge)
                },
                1_000,
                now
            )
            .ok
    );

    // Normalized TargetRelative arrow with identical endpoints (`from == to`).
    let mut zero_arrow = mark_spec(
        "zero-arrow",
        "sess-num",
        1,
        GuidanceMarkGeometry::Arrow {
            from: Point2 { x: 0.5, y: 0.5 },
            to: Point2 { x: 0.5, y: 0.5 },
        },
    );
    zero_arrow.anchor = GuidanceAnchor::TargetRelative { normalized: true };
    assert!(
        !store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(zero_arrow)
                },
                1_010,
                now
            )
            .ok
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn screen_scoped_marks_do_not_spill_across_displays() {
    use crate::guidance::build_surface_primitives;
    use crate::surface_host::geometry::OutputGeometry;

    let mut store = GuidanceStore::new();
    let now = Instant::now();
    let mut env = default_env();
    env.screens.push(ScreenDescriptor {
        screen_id: "display-2".to_string(),
        origin_x: 1440.0,
        origin_y: 0.0,
        width: 1440.0,
        height: 900.0,
    });

    // Place a mark right near the display-1 / display-2 seam, scoped exclusively to display-1.
    let mut seam_mark = mark_spec(
        "seam-halo",
        "sess-multi",
        1,
        GuidanceMarkGeometry::Halo {
            center: Point2 {
                x: 1438.0,
                y: 200.0,
            },
            radius_px: 30.0,
        },
    );
    seam_mark.scope.screen_id = Some("display-1".to_string());
    assert!(
        store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(seam_mark)
                },
                1_000,
                now
            )
            .ok
    );

    let frame = store.resolve_frame(&env, 1_010, now);
    assert_eq!(frame.marks.len(), 1);

    let out1 = Some(OutputGeometry {
        position: (0, 0),
        logical_size: Some((1440, 900)),
        px_per_mm: 4.7,
        render_scale: 1.0,
        refresh_mhz: Some(60_000),
    });
    let out2 = Some(OutputGeometry {
        position: (1440, 0),
        logical_size: Some((1440, 900)),
        px_per_mm: 4.7,
        render_scale: 1.0,
        refresh_mhz: Some(60_000),
    });

    let prims_d1 = build_surface_primitives(&frame, out1, Some("display-1"), 1440, 900, 1.0);
    let prims_d2 = build_surface_primitives(&frame, out2, Some("display-2"), 1440, 900, 1.0);
    assert!(!prims_d1.is_empty(), "display-1 should render seam-halo");
    assert!(
        prims_d2.is_empty(),
        "display-2 must not render a mark scoped exclusively to display-1"
    );
    // Verify direct u32 flags carry non-zero primitive kind without f32 bit-packing.
    assert_ne!(prims_d1[0].flags & 0xFF, 0);
}

#[test]
fn space_became_inactive_clears_region_marks_and_observed_screen_marks() {
    let mut store = GuidanceStore::new();
    let now = Instant::now();

    // 1. Region mark (`window_id: None`, `screen_id: None`) cleared on `SpaceBecameInactive { screen_id: None }`.
    let region_mark = mark_spec(
        "region-1",
        "sess-space",
        1,
        GuidanceMarkGeometry::Point {
            position: Point2 { x: 100.0, y: 100.0 },
            radius_px: Some(8.0),
        },
    );
    assert!(
        store
            .apply(
                GuidanceCommand::UpsertMark {
                    mark: Box::new(region_mark)
                },
                1_000,
                now
            )
            .ok
    );
    let cleared = store.apply(
        GuidanceCommand::Invalidate {
            event: GuidanceInvalidationEvent::SpaceBecameInactive { screen_id: None },
        },
        1_010,
        now,
    );
    assert!(cleared.ok && cleared.changed);
    assert_eq!(store.status().active_mark_count, 0);

    // 2. Window mark without explicit `scope.screen_id` whose observation lies on `display-1`
    //    must be cleared when `SpaceBecameInactive { screen_id: Some("display-1") }` fires,
    //    while a mark on `display-2` remains.
    assert!(
        store
            .apply(
                GuidanceCommand::UpdateTarget {
                    observation: GuidanceTargetObservation {
                        window_id: "w1".to_string(),
                        control_id: None,
                        owner_pid: Some(100),
                        target_revision: Some(1),
                        screen_id: Some("display-1".to_string()),
                        bounds: Some(GuidanceRect {
                            x: 10.0,
                            y: 10.0,
                            width: 100.0,
                            height: 100.0,
                        }),
                        on_active_space: true,
                        ambiguous: false,
                        has_reliable_transform: true,
                    },
                },
                1_020,
                now,
            )
            .ok
    );
    assert!(
        store
            .apply(
                GuidanceCommand::UpdateTarget {
                    observation: GuidanceTargetObservation {
                        window_id: "w2".to_string(),
                        control_id: None,
                        owner_pid: Some(200),
                        target_revision: Some(1),
                        screen_id: Some("display-2".to_string()),
                        bounds: Some(GuidanceRect {
                            x: 1500.0,
                            y: 10.0,
                            width: 100.0,
                            height: 100.0,
                        }),
                        on_active_space: true,
                        ambiguous: false,
                        has_reliable_transform: true,
                    },
                },
                1_021,
                now,
            )
            .ok
    );
    let mut m1 = mark_spec(
        "m-w1",
        "sess-space",
        1,
        GuidanceMarkGeometry::Point {
            position: Point2 { x: 20.0, y: 20.0 },
            radius_px: Some(8.0),
        },
    );
    m1.scope.target.window_id = Some("w1".to_string());
    let mut m2 = mark_spec(
        "m-w2",
        "sess-space",
        1,
        GuidanceMarkGeometry::Point {
            position: Point2 { x: 1520.0, y: 20.0 },
            radius_px: Some(8.0),
        },
    );
    m2.scope.target.window_id = Some("w2".to_string());
    assert!(
        store
            .apply(
                GuidanceCommand::UpsertMark { mark: Box::new(m1) },
                1_022,
                now
            )
            .ok
    );
    assert!(
        store
            .apply(
                GuidanceCommand::UpsertMark { mark: Box::new(m2) },
                1_023,
                now
            )
            .ok
    );

    let d1_inactive = store.apply(
        GuidanceCommand::Invalidate {
            event: GuidanceInvalidationEvent::SpaceBecameInactive {
                screen_id: Some("display-1".to_string()),
            },
        },
        1_030,
        now,
    );
    assert!(d1_inactive.ok && d1_inactive.changed);
    let remaining: Vec<_> = store.status().marks.into_iter().map(|m| m.id).collect();
    assert_eq!(remaining, vec!["m-w2".to_string()]);
}

#[test]
fn observations_and_session_generations_stay_strictly_bounded() {
    let mut store = GuidanceStore::new();
    let now = Instant::now();

    // Anchor one mark to window "active-w" control "ctrl-0".
    let mut m = mark_spec(
        "m-active",
        "sess-0",
        1,
        GuidanceMarkGeometry::Point {
            position: Point2 { x: 0.5, y: 0.5 },
            radius_px: Some(6.0),
        },
    );
    m.scope.target.window_id = Some("active-w".to_string());
    m.scope.target.control_id = Some("ctrl-0".to_string());
    m.anchor = GuidanceAnchor::TargetRelative { normalized: true };
    assert!(
        store
            .apply(
                GuidanceCommand::UpsertMark { mark: Box::new(m) },
                1_000,
                now
            )
            .ok
    );

    // Spam 220 distinct control_id observations on the same active window.
    for i in 0..220_u32 {
        assert!(
            store
                .apply(
                    GuidanceCommand::UpdateTarget {
                        observation: GuidanceTargetObservation {
                            window_id: "active-w".to_string(),
                            control_id: Some(format!("ctrl-{i}")),
                            owner_pid: Some(10),
                            target_revision: Some(1),
                            screen_id: Some("display-1".to_string()),
                            bounds: Some(GuidanceRect {
                                x: 10.0,
                                y: 10.0,
                                width: 50.0,
                                height: 20.0,
                            }),
                            on_active_space: true,
                            ambiguous: false,
                            has_reliable_transform: true,
                        },
                    },
                    1_000 + u64::from(i),
                    now,
                )
                .ok
        );
    }
    // Active mark's own observation ("ctrl-0") was preserved while unreferenced ones were pruned.
    let frame = store.resolve_frame(&default_env(), 1_300, now);
    assert_eq!(frame.marks.len(), 1);

    // Cycle 200 short-lived sessions and verify session table pruning does not break active session-0.
    for i in 1..=200_u32 {
        let sess = format!("transient-{i}");
        let tm = mark_spec(
            &format!("tm-{i}"),
            &sess,
            1,
            GuidanceMarkGeometry::Point {
                position: Point2 { x: 10.0, y: 10.0 },
                radius_px: None,
            },
        );
        assert!(
            store
                .apply(
                    GuidanceCommand::UpsertMark { mark: Box::new(tm) },
                    2_000 + u64::from(i),
                    now
                )
                .ok
        );
        assert!(
            store
                .apply(
                    GuidanceCommand::ClearSession {
                        session_id: sess,
                        generation: None,
                        reason: GuidanceClearReason::ExplicitClear,
                    },
                    2_000 + u64::from(i),
                    now
                )
                .ok
        );
    }
    assert_eq!(store.status().active_mark_count, 1);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod gpu_tests {
    use super::*;
    use crate::guidance::build_surface_primitives;
    use crate::renderer::test_support::{GuidanceRenderInput, render_guidance_rgba, test_device};
    use crate::surface_host::geometry::OutputGeometry;

    fn non_transparent_pixels(rgba: &[u8]) -> usize {
        rgba.as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 0)
            .count()
    }

    fn render(
        device: &::wgpu::Device,
        queue: &::wgpu::Queue,
        render_scale: f32,
        now_ms: u64,
        reduced_motion: bool,
        primitives: &[crate::guidance::GuidancePrimitive],
    ) -> Vec<u8> {
        render_guidance_rgba(
            device,
            queue,
            GuidanceRenderInput {
                logical_width: 320,
                logical_height: 240,
                render_scale,
                now_ms,
                reduced_motion,
                primitives,
            },
        )
    }

    fn percentile_us(sorted: &[u64], pct: usize) -> u64 {
        if sorted.is_empty() {
            return 0;
        }
        let idx = ((sorted.len() - 1) * pct) / 100;
        sorted[idx]
    }

    #[test]
    fn gpu_renders_every_typed_mark_scales_reduced_motion_and_leaves_zero_residual_pixels() {
        let Some((device, queue)) = test_device() else {
            eprintln!("skipping guidance GPU test: no adapter available");
            return;
        };

        let env = default_env();
        let output = Some(OutputGeometry {
            position: (0, 0),
            logical_size: Some((320, 240)),
            px_per_mm: 4.7,
            render_scale: 1.0,
            refresh_mhz: Some(60_000),
        });
        let now = Instant::now();

        // 1. Verify each of the 7 mark kinds renders non-zero visible pixels.
        let cases: Vec<(&str, GuidanceMarkGeometry, GuidanceAnchor)> = vec![
            (
                "point",
                GuidanceMarkGeometry::Point {
                    position: Point2 { x: 80.0, y: 80.0 },
                    radius_px: Some(10.0),
                },
                GuidanceAnchor::DesktopLogical,
            ),
            (
                "halo",
                GuidanceMarkGeometry::Halo {
                    center: Point2 { x: 160.0, y: 120.0 },
                    radius_px: 30.0,
                },
                GuidanceAnchor::DesktopLogical,
            ),
            (
                "rectangle",
                GuidanceMarkGeometry::Rectangle {
                    bounds: GuidanceRect {
                        x: 50.0,
                        y: 50.0,
                        width: 120.0,
                        height: 60.0,
                    },
                    corner_radius_px: Some(8.0),
                },
                GuidanceAnchor::DesktopLogical,
            ),
            (
                "arrow",
                GuidanceMarkGeometry::Arrow {
                    from: Point2 { x: 40.0, y: 40.0 },
                    to: Point2 { x: 180.0, y: 140.0 },
                },
                GuidanceAnchor::DesktopLogical,
            ),
            (
                "label",
                GuidanceMarkGeometry::Label {
                    position: Point2 { x: 30.0, y: 90.0 },
                    text: "\x1b[31m<b>Click OK</b>\u{202E}".to_string(),
                },
                GuidanceAnchor::DesktopLogical,
            ),
            (
                "ink_stroke",
                GuidanceMarkGeometry::InkStroke {
                    points: vec![
                        Point2 { x: 30.0, y: 160.0 },
                        Point2 { x: 90.0, y: 140.0 },
                        Point2 { x: 160.0, y: 180.0 },
                        Point2 { x: 240.0, y: 150.0 },
                    ],
                    width_px: Some(4.0),
                },
                GuidanceAnchor::DesktopLogical,
            ),
            (
                "pending_decision",
                GuidanceMarkGeometry::PendingDecision {
                    bounds: GuidanceRect {
                        x: 80.0,
                        y: 70.0,
                        width: 140.0,
                        height: 64.0,
                    },
                    decision_id: "dec-gpu-1".to_string(),
                    action_hint: Some("APPROVE".to_string()),
                },
                GuidanceAnchor::PixelRegion {
                    unit: GuidanceCoordinateUnit::PixelRegion,
                    transform: GuidancePixelTransform {
                        origin_x: 0.0,
                        origin_y: 0.0,
                        scale_x: 1.0,
                        scale_y: 1.0,
                        mapping_id: Some("pixel-map-1".to_string()),
                    },
                },
            ),
        ];

        for (name, geom, anchor) in cases {
            let mut store = GuidanceStore::new();
            let mut spec = mark_spec(name, "sess-gpu", 1, geom);
            spec.anchor = anchor;
            assert!(
                store
                    .apply(
                        GuidanceCommand::UpsertMark {
                            mark: Box::new(spec)
                        },
                        1_000,
                        now
                    )
                    .ok,
                "failed to upsert {name}"
            );
            let frame = store.resolve_frame(&env, 1_010, now);
            assert_eq!(frame.marks.len(), 1, "expected 1 resolved mark for {name}");
            let prims_1x =
                build_surface_primitives(&frame, output, Some("display-1"), 320, 240, 1.0);
            assert!(!prims_1x.is_empty(), "expected GPU primitives for {name}");
            let rgba_1x = render(&device, &queue, 1.0, 500, false, &prims_1x);
            let lit_1x = non_transparent_pixels(&rgba_1x);
            assert!(lit_1x > 20, "{name} drew too few pixels at 1x: {lit_1x}");

            // 2x HiDPI scale check: pixel area grows cleanly (~4x).
            let prims_2x =
                build_surface_primitives(&frame, output, Some("display-1"), 320, 240, 2.0);
            let rgba_2x = render(&device, &queue, 2.0, 500, false, &prims_2x);
            let lit_2x = non_transparent_pixels(&rgba_2x);
            assert!(
                lit_2x > lit_1x * 2,
                "{name} did not scale at 2x: 1x={lit_1x} 2x={lit_2x}"
            );

            // Pending-decision color signature: amber (R > B), distinct from guide cyan (B > R).
            if name == "pending_decision" {
                let amber_pixels = rgba_1x
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|px| px[3] > 80 && px[0] > px[2])
                    .count();
                assert!(
                    amber_pixels > 40,
                    "pending_decision should render amber/gold pixels"
                );
            } else if name == "rectangle" {
                let cyan_pixels = rgba_1x
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|px| px[3] > 80 && px[2] > px[0])
                    .count();
                assert!(
                    cyan_pixels > 40,
                    "guide rectangle should render cyan pixels"
                );
            }

            // Expiry leaves ZERO residual pixels.
            let expired_frame = store.resolve_frame(&env, 10_000, now);
            assert!(expired_frame.is_empty());
            let empty_prims =
                build_surface_primitives(&expired_frame, output, Some("display-1"), 320, 240, 1.0);
            let cleared_rgba = render(&device, &queue, 1.0, 10_000, false, &empty_prims);
            assert_eq!(
                non_transparent_pixels(&cleared_rgba),
                0,
                "{name} left residual pixels after expiry"
            );
        }

        // 2. Reduced-motion mode: pending_decision pixels are bit-identical across timestamps.
        let mut store = GuidanceStore::new();
        let spec = mark_spec(
            "rm-pending",
            "sess-rm",
            1,
            GuidanceMarkGeometry::PendingDecision {
                bounds: GuidanceRect {
                    x: 80.0,
                    y: 70.0,
                    width: 120.0,
                    height: 50.0,
                },
                decision_id: "dec-rm".to_string(),
                action_hint: None,
            },
        );
        assert!(
            store
                .apply(
                    GuidanceCommand::UpsertMark {
                        mark: Box::new(spec)
                    },
                    1_000,
                    now
                )
                .ok
        );
        assert!(
            store
                .apply(
                    GuidanceCommand::SetReducedMotion { enabled: true },
                    1_005,
                    now
                )
                .ok
        );
        let rm_frame = store.resolve_frame(&env, 1_010, now);
        assert!(
            !rm_frame.animating,
            "reduced motion must disable continuous animation ticks"
        );
        let prims = build_surface_primitives(&rm_frame, output, Some("display-1"), 320, 240, 1.0);
        let frame_a = render(&device, &queue, 1.0, 100, true, &prims);
        let frame_b = render(&device, &queue, 1.0, 1_350, true, &prims);
        assert_eq!(
            frame_a, frame_b,
            "reduced motion must render identical static pixels across timestamps"
        );

        // 3. Measure first-paint and clear p50/p95 across 15 iterations (including pending_decision).
        let mut first_paint_samples = Vec::new();
        let mut clear_samples = Vec::new();
        for iter in 0..15_u64 {
            let mut mstore = GuidanceStore::new();
            let t_create = Instant::now();
            let m = mark_spec(
                "bench-pending",
                "sess-bench",
                1,
                GuidanceMarkGeometry::PendingDecision {
                    bounds: GuidanceRect {
                        x: 60.0,
                        y: 60.0,
                        width: 100.0,
                        height: 44.0,
                    },
                    decision_id: format!("dec-{iter}"),
                    action_hint: Some("APPROVE".to_string()),
                },
            );
            assert!(
                mstore
                    .apply(
                        GuidanceCommand::UpsertMark { mark: Box::new(m) },
                        5_000 + iter * 10,
                        t_create
                    )
                    .ok
            );
            let f = mstore.resolve_frame(&env, 5_000 + iter * 10, Instant::now());
            let p = build_surface_primitives(&f, output, Some("display-1"), 320, 240, 1.0);
            let img = render(&device, &queue, 1.0, 500, false, &p);
            assert!(non_transparent_pixels(&img) > 0);
            mstore.record_presented(&f, Instant::now());
            let fp_us = mstore
                .status()
                .last_pending_decision_first_paint_us
                .expect("pending_decision first_paint_us recorded");
            first_paint_samples.push(fp_us);

            let t_clear = Instant::now();
            assert!(
                mstore
                    .apply(
                        GuidanceCommand::ClearAll {
                            reason: GuidanceClearReason::Refused
                        },
                        5_005 + iter * 10,
                        t_clear,
                    )
                    .ok
            );
            let cf = mstore.resolve_frame(&env, 5_005 + iter * 10, Instant::now());
            let cp = build_surface_primitives(&cf, output, Some("display-1"), 320, 240, 1.0);
            let cimg = render(&device, &queue, 1.0, 505, false, &cp);
            assert_eq!(non_transparent_pixels(&cimg), 0);
            mstore.record_presented(&cf, Instant::now());
            let clr_us = mstore.status().last_clear_us.expect("clear_us recorded");
            clear_samples.push(clr_us);
        }
        first_paint_samples.sort_unstable();
        clear_samples.sort_unstable();
        let fp_p50 = percentile_us(&first_paint_samples, 50);
        let fp_p95 = percentile_us(&first_paint_samples, 95);
        let clr_p50 = percentile_us(&clear_samples, 50);
        let clr_p95 = percentile_us(&clear_samples, 95);
        assert!(
            fp_p95 < 250_000,
            "unexpectedly slow GPU first-paint p95: {fp_p95}us"
        );
        assert!(
            clr_p95 < 250_000,
            "unexpectedly slow GPU clear p95: {clr_p95}us"
        );
        eprintln!(
            "guidance GPU metrics (15 samples): first_paint p50={fp_p50}us p95={fp_p95}us | clear p50={clr_p50}us p95={clr_p95}us | residual_pixels=0"
        );
    }
}
