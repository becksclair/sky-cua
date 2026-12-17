use super::benchmark::{
    PROTECTED_SENTINEL, build_equal_labels_snapshot, build_finder_list_snapshots,
    build_four_button_snapshots, make_node, run_offline_benchmark,
};
use super::*;
use sky_cua_platform::model::ElementTextReadback;

#[test]
fn scoped_control_id_round_trips_and_rejects_ax_backend_refs() {
    let scope = ScopeKey::new("sess-174", 4242, 9001);
    let id = ScopedControlId::new(&scope, 77);
    assert_eq!(id.as_str(), "sc:sess-174:p4242:w9001:n77");
    assert_eq!(id.parse(), Some((scope.clone(), 77)));
    assert!(id.belongs_to(&scope));
    assert!(!id.belongs_to(&ScopeKey::new("sess-other", 4242, 9001)));
    assert!(!id.belongs_to(&ScopeKey::new("sess-174", 4242, 9002)));

    let ax_ref: ScopedControlId = serde_json::from_str("\"ax:pid=4242;gen=1;idx=0\"").unwrap();
    assert!(ax_ref.parse().is_none());
    assert!(!ax_ref.belongs_to(&scope));
}

#[test]
fn delta_represents_add_update_reparent_delete_and_reconstructs_exact_full_map() {
    let scope = ScopeKey::new("reparent-test", 500, 12);
    let wb = crate::coords::desktop_rect(0.0, 0.0, 600.0, 400.0);

    let s1 = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 1,
        window_title: Some("Demo".into()),
        window_bounds: Some(wb.clone()),
        nodes: vec![
            make_node(
                1,
                None,
                0,
                None,
                "window",
                Some("Demo"),
                Some("ax_role=AXWindow"),
                &[],
                &["ax", "enabled"],
                Some((0.0, 0.0, 600.0, 400.0)),
            ),
            make_node(
                2,
                Some(1),
                1,
                Some(0),
                "button",
                Some("7"),
                Some("ax_role=AXButton identifier=a"),
                &["click"],
                &["ax", "enabled"],
                Some((20.0, 20.0, 80.0, 30.0)),
            ),
            make_node(
                3,
                Some(1),
                2,
                Some(0),
                "button",
                Some("%"),
                Some("ax_role=AXButton identifier=pct"),
                &["click"],
                &["ax", "enabled"],
                Some((120.0, 20.0, 80.0, 30.0)),
            ),
            make_node(
                4,
                Some(1),
                3,
                Some(0),
                "button",
                Some("7"),
                Some("ax_role=AXButton identifier=b"),
                &["click"],
                &["ax", "enabled"],
                Some((220.0, 20.0, 80.0, 30.0)),
            ),
            make_node(
                5,
                Some(1),
                4,
                Some(0),
                "button",
                Some("Old"),
                Some("ax_role=AXButton identifier=old"),
                &["click"],
                &["ax", "enabled"],
                Some((320.0, 20.0, 80.0, 30.0)),
            ),
            // Extra unchanged buttons so the delta is smaller than a full reset.
            make_node(
                7,
                Some(1),
                5,
                Some(0),
                "button",
                Some("One"),
                Some("ax_role=AXButton identifier=one"),
                &["click", "activate", "focus"],
                &["ax", "enabled"],
                Some((20.0, 80.0, 80.0, 30.0)),
            ),
            make_node(
                8,
                Some(1),
                6,
                Some(0),
                "button",
                Some("Two"),
                Some("ax_role=AXButton identifier=two"),
                &["click", "activate", "focus"],
                &["ax", "enabled"],
                Some((120.0, 80.0, 80.0, 30.0)),
            ),
            make_node(
                9,
                Some(1),
                7,
                Some(0),
                "button",
                Some("Three"),
                Some("ax_role=AXButton identifier=three"),
                &["click", "activate", "focus"],
                &["ax", "enabled"],
                Some((220.0, 80.0, 80.0, 30.0)),
            ),
            make_node(
                10,
                Some(1),
                8,
                Some(0),
                "button",
                Some("Four"),
                Some("ax_role=AXButton identifier=four"),
                &["click", "activate", "focus"],
                &["ax", "enabled"],
                Some((320.0, 80.0, 80.0, 30.0)),
            ),
        ],
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 20,
    };

    // Rev 2: "%" updated (disabled), "7b" kept, "7a" reparented under "7b",
    // "Old" deleted, "New" added.
    let s2 = SourceSnapshot {
        scope: scope.clone(),
        base_revision: Some(1),
        revision: 2,
        window_title: Some("Demo".into()),
        window_bounds: Some(wb),
        nodes: vec![
            s1.nodes[0].clone(),
            make_node(
                3,
                Some(1),
                1,
                Some(0),
                "button",
                Some("%"),
                Some("ax_role=AXButton identifier=pct"),
                &["click"],
                &["ax", "disabled"],
                Some((120.0, 20.0, 80.0, 30.0)),
            ),
            make_node(
                4,
                Some(1),
                2,
                Some(0),
                "button",
                Some("7"),
                Some("ax_role=AXButton identifier=b"),
                &["click"],
                &["ax", "enabled"],
                Some((220.0, 20.0, 80.0, 30.0)),
            ),
            make_node(
                2,
                Some(4),
                3,
                Some(2),
                "button",
                Some("7"),
                Some("ax_role=AXButton identifier=a"),
                &["click"],
                &["ax", "enabled"],
                Some((20.0, 20.0, 80.0, 30.0)),
            ),
            make_node(
                6,
                Some(1),
                4,
                Some(0),
                "button",
                Some("New"),
                Some("ax_role=AXButton identifier=new"),
                &["click"],
                &["ax", "enabled"],
                Some((420.0, 20.0, 80.0, 30.0)),
            ),
            s1.nodes[5].clone(),
            s1.nodes[6].clone(),
            s1.nodes[7].clone(),
            s1.nodes[8].clone(),
        ],
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 20,
    };

    let budget = CompactContextBudget::default();
    let req = ProjectionRequest::default();
    let mut producer = CompactContextProducer::new(budget);
    let u1 = producer.emit(&s1, &req);
    let u2 = producer.emit(&s2, &req);

    let CompactContextUpdate::Delta(ref delta) = u2 else {
        panic!("expected incremental Delta, got Reset");
    };
    assert!(
        delta
            .changes
            .iter()
            .any(|c| matches!(c, CompactControlChange::Add { control } if control.id == ScopedControlId::new(&scope, 6)))
    );
    assert!(
        delta
            .changes
            .iter()
            .any(|c| matches!(c, CompactControlChange::Update { control } if control.id == ScopedControlId::new(&scope, 3)))
    );
    assert!(
        delta
            .changes
            .iter()
            .any(|c| matches!(c, CompactControlChange::Reparent { control } if control.id == ScopedControlId::new(&scope, 2)))
    );
    assert!(
        delta
            .changes
            .iter()
            .any(|c| matches!(c, CompactControlChange::Delete { id } if id == &ScopedControlId::new(&scope, 5)))
    );

    let mut client = CompactContextClient::new(scope);
    client.apply(&u1).unwrap();
    client.apply(&u2).unwrap();
    let full2 = project_snapshot(&s2, &req, &budget);
    assert!(client.current().unwrap().structurally_equivalent(&full2));
}

#[test]
fn active_dialog_and_focused_neighbors_survive_tight_element_cap() {
    let scope = ScopeKey::new("dialog-priority", 700, 33);
    let (mut s1, _) = build_finder_list_snapshots(&scope);
    // Attach an active modal dialog at the end of the 240-row tree.
    let dialog_id = 9000;
    let confirm_id = 9001;
    s1.nodes.push(make_node(
        dialog_id,
        Some(1),
        s1.nodes.len(),
        Some(0),
        "dialog",
        Some("Delete Item"),
        Some("ax_role=AXSheet identifier=confirm-sheet"),
        &[],
        &["ax", "enabled"],
        Some((180.0, 180.0, 300.0, 140.0)),
    ));
    s1.nodes.push(make_node(
        confirm_id,
        Some(dialog_id),
        s1.nodes.len(),
        Some(s1.nodes.len() - 1),
        "button",
        Some("Confirm Delete"),
        Some("ax_role=AXButton identifier=confirm-delete"),
        &["click", "activate"],
        &["ax", "enabled"],
        Some((340.0, 260.0, 120.0, 32.0)),
    ));

    let budget = CompactContextBudget {
        max_elements: 16,
        max_neighbors: 2,
        ..CompactContextBudget::default()
    };
    let map = project_snapshot(&s1, &ProjectionRequest::default(), &budget);
    assert_eq!(map.completeness, Completeness::Bounded);
    assert!(map.surface_signals.has_active_dialog);
    assert_eq!(map.active_dialogs.len(), 1);
    assert!(
        map.controls
            .iter()
            .any(|c| c.label.as_deref() == Some("Confirm Delete")
                && c.dialog.as_deref() == Some("Delete Item"))
    );
    // Focused row (12) and its immediate neighbors (11, 13) must also be present.
    assert!(
        map.controls
            .iter()
            .any(|c| c.label.as_deref() == Some("Project-012.txt") && c.state.focused)
    );
    assert!(
        map.controls
            .iter()
            .any(|c| c.label.as_deref() == Some("Project-011.txt"))
    );
    assert!(
        map.controls
            .iter()
            .any(|c| c.label.as_deref() == Some("Project-013.txt"))
    );
}

#[test]
fn clipped_and_unlabeled_controls_route_to_scoped_image_fallback() {
    let scope = ScopeKey::new("clipped-test", 800, 44);
    let wb = crate::coords::desktop_rect(100.0, 100.0, 300.0, 200.0);
    let snapshot = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 1,
        window_title: Some("Clipped".into()),
        window_bounds: Some(wb.clone()),
        nodes: vec![
            make_node(
                1,
                None,
                0,
                None,
                "window",
                Some("Clipped"),
                Some("ax_role=AXWindow"),
                &[],
                &["ax", "enabled"],
                Some((wb.x, wb.y, wb.width, wb.height)),
            ),
            // Partially clipped across the right edge of the window (x=350..450 vs 100..400).
            make_node(
                2,
                Some(1),
                1,
                Some(0),
                "button",
                Some("Next"),
                Some("ax_role=AXButton"),
                &["click"],
                &["ax", "enabled"],
                Some((350.0, 140.0, 100.0, 32.0)),
            ),
            // Unlabeled icon button.
            make_node(
                3,
                Some(1),
                2,
                Some(0),
                "button",
                None,
                Some("ax_role=AXButton"),
                &["click"],
                &["ax", "enabled"],
                Some((120.0, 140.0, 32.0, 32.0)),
            ),
        ],
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 9,
    };

    let map = project_snapshot(
        &snapshot,
        &ProjectionRequest::default(),
        &CompactContextBudget::default(),
    );
    assert_eq!(map.surface_signals.clipped_controls, 1);
    assert_eq!(map.surface_signals.unlabeled_controls, 1);

    let next_decision = decide_target(
        &map,
        &ControlQuery::by_label("button", "Next"),
        &scope,
        Some(1),
    );
    assert!(matches!(
        next_decision,
        TargetDecision::RequestScopedImage {
            reason: ImageFallbackReason::ClippedControl,
            crop_bounds: Some(_),
            ..
        }
    ));

    let unlabeled_decision = decide_target(
        &map,
        &ControlQuery {
            role: Some("button".into()),
            ..ControlQuery::default()
        },
        &scope,
        Some(1),
    );
    assert!(matches!(
        unlabeled_decision,
        TargetDecision::StopForDisambiguation {
            reason: DisambiguationReason::InsufficientQuery,
            ..
        }
    ));
}

#[test]
fn omitted_same_name_sibling_still_triggers_disambiguation_stop() {
    let scope = ScopeKey::new("omitted-dup", 801, 45);
    let wb = crate::coords::desktop_rect(0.0, 0.0, 500.0, 400.0);
    let mut nodes = vec![make_node(
        1,
        None,
        0,
        None,
        "window",
        Some("List"),
        Some("ax_role=AXWindow"),
        &[],
        &["ax", "enabled"],
        Some((0.0, 0.0, 500.0, 400.0)),
    )];
    // Focused "Remove" button at top, plus 10 filler buttons, plus an off-screen
    // second "Remove" button that will be omitted by `max_elements = 4`.
    nodes.push(make_node(
        2,
        Some(1),
        1,
        Some(0),
        "button",
        Some("Remove"),
        Some("ax_role=AXButton identifier=rm-1"),
        &["click"],
        &["ax", "enabled", "focused"],
        Some((20.0, 20.0, 80.0, 30.0)),
    ));
    for i in 0..8usize {
        let name = format!("Item {i}");
        nodes.push(make_node(
            10 + i as u64,
            Some(1),
            nodes.len(),
            Some(0),
            "button",
            Some(&name),
            Some("ax_role=AXButton"),
            &["click"],
            &["ax", "enabled"],
            Some((20.0, 60.0 + i as f64 * 32.0, 80.0, 28.0)),
        ));
    }
    nodes.push(make_node(
        99,
        Some(1),
        nodes.len(),
        Some(0),
        "button",
        Some("Remove"),
        Some("ax_role=AXButton identifier=rm-2"),
        &["click"],
        &["ax", "enabled", "offscreen"],
        Some((20.0, 900.0, 80.0, 30.0)),
    ));

    let snapshot = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 1,
        window_title: Some("List".into()),
        window_bounds: Some(wb),
        nodes,
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 30,
    };
    let budget = CompactContextBudget {
        max_elements: 4,
        ..CompactContextBudget::default()
    };
    let map = project_snapshot(&snapshot, &ProjectionRequest::default(), &budget);
    // Only one "Remove" fits in `controls`, yet `same_name_count == 2` warns
    // that an omitted duplicate exists in scope.
    let rm_controls: Vec<_> = map
        .controls
        .iter()
        .filter(|c| c.label.as_deref() == Some("Remove"))
        .collect();
    assert_eq!(rm_controls.len(), 1);
    assert_eq!(rm_controls[0].disambiguation.same_name_count, 2);

    let decision = decide_target(
        &map,
        &ControlQuery::by_label("button", "Remove"),
        &scope,
        Some(1),
    );
    assert!(matches!(
        decision,
        TargetDecision::StopForDisambiguation {
            reason: DisambiguationReason::AmbiguousWithOmittedSibling,
            ..
        }
    ));

    // Providing the exact identifier resolves it uniquely.
    let disambiguated = decide_target(
        &map,
        &ControlQuery::by_label("button", "Remove").with_identifier("rm-1"),
        &scope,
        Some(1),
    );
    assert!(matches!(disambiguated, TargetDecision::UseControl { .. }));

    // Two rows can use the same local identifier. Hiding one behind the
    // budget must not turn a known duplicate into a unique match.
    let mut repeated = snapshot.clone();
    repeated.nodes.last_mut().unwrap().data.description =
        Some("ax_role=AXButton identifier=rm-1".into());
    let query = ControlQuery::by_label("button", "Remove").with_identifier("rm-1");
    for max_elements in [64, 4] {
        let limits = CompactContextBudget {
            max_elements,
            ..budget
        };
        let current = project_snapshot(&repeated, &ProjectionRequest::default(), &limits);
        let choice = decide_target(&current, &query, &scope, Some(1));
        assert!(
            matches!(choice, TargetDecision::StopForDisambiguation { .. }),
            "duplicate identifier at max_elements={max_elements}: {choice:?}"
        );
    }
    // A caller can omit the role. A link and button with the same label
    // must still be ambiguous if only one makes it into the projection.
    let mut mixed = snapshot;
    let last = &mut mixed.nodes.last_mut().unwrap().data;
    last.role = "link".into();
    last.description = Some("ax_role=AXLink identifier=rm-2".into());
    let mut any_role = ControlQuery::by_label("button", "Remove");
    any_role.role = None;
    for max_elements in [64, 4] {
        let limits = CompactContextBudget {
            max_elements,
            ..budget
        };
        let current = project_snapshot(&mixed, &ProjectionRequest::default(), &limits);
        let choice = decide_target(&current, &any_role, &scope, Some(1));
        assert!(
            matches!(choice, TargetDecision::StopForDisambiguation { .. }),
            "mixed roles at max_elements={max_elements}: {choice:?}"
        );
    }
}

#[test]
fn producer_bounds_retained_revisions_and_sessions() {
    let budget = CompactContextBudget {
        max_retained_revisions: 2,
        max_retained_sessions: 3,
        ..CompactContextBudget::default()
    };
    let mut producer = CompactContextProducer::new(budget);
    let req = ProjectionRequest::default();

    for sess_idx in 0..5u32 {
        let scope = ScopeKey::new(format!("s-{sess_idx}"), 100 + sess_idx as i32, sess_idx + 1);
        let (mut s1, _) = build_four_button_snapshots(&scope);
        for rev in 1..=4u64 {
            s1.base_revision = (rev > 1).then_some(rev - 1);
            s1.revision = rev;
            let _ = producer.emit(&s1, &req);
        }
        assert!(producer.retained_revisions(&scope) <= 2);
    }
    assert_eq!(producer.retained_sessions(), 3);
}

#[test]
fn utf8_truncation_stays_char_boundary_safe_and_under_budget() {
    let multibyte = "界🦀é".repeat(40);
    for limit in [3usize, 4, 7, 16, 64] {
        let (out, truncated) = truncate_utf8_with_ellipsis(&multibyte, limit);
        assert!(truncated);
        assert!(out.len() <= limit);
        assert!(out.ends_with('…'));
    }
    let (empty, truncated) = truncate_utf8_with_ellipsis(&multibyte, 2);
    assert!(truncated && empty.is_empty());
}

#[test]
fn window_title_truncation_round_trips_in_resets_and_deltas() {
    let scope = ScopeKey::new("long-title", 900, 77);
    let (mut first, mut next) = build_four_button_snapshots(&scope);
    let budget = CompactContextBudget::default();
    let req = ProjectionRequest::default();
    let prefix = "x".repeat(budget.max_label_bytes - '界'.len_utf8());
    first.window_title = Some(format!("{prefix}界"));
    next.window_title = Some(format!("{prefix}🦀"));

    let mut producer = CompactContextProducer::new(budget);
    let mut client = CompactContextClient::new(scope.clone());
    let base = producer.emit(&first, &req);
    client.apply(&base).unwrap();
    assert_eq!(base.completeness(), Completeness::Complete);
    assert_eq!(client.current().unwrap().window_title, first.window_title);

    let delta = producer.emit(&next, &req);
    assert!(!delta.is_reset());
    let reset = CompactContextProducer::new(budget).emit(&next, &req);
    assert!(reset.is_reset());
    let mut fresh = CompactContextClient::new(scope);
    client.apply(&delta).unwrap();
    fresh.apply(&reset).unwrap();

    let map = client.current().unwrap();
    assert_eq!(map.completeness, Completeness::Bounded);
    assert_eq!(client.base_revision(), Some(next.revision));
    assert_eq!(map.omissions.truncated_strings, 1);
    assert_eq!(map.window_title, Some(format!("{prefix}…")));
    assert!(map.structurally_equivalent(fresh.current().unwrap()));
}

#[test]
fn lost_observer_events_require_resync_even_after_a_full_walk() {
    let scope = ScopeKey::new("observer-gap", 900, 77);
    let (first, mut snapshot) = build_four_button_snapshots(&scope);
    let mut producer = CompactContextProducer::default();
    let req = ProjectionRequest::default();
    let mut client = CompactContextClient::new(scope);
    client.apply(&producer.emit(&first, &req)).unwrap();
    assert_eq!(client.base_revision(), Some(first.revision));

    // The AX tracker reports lost events separately from a partial tree walk.
    assert!(!snapshot.partial);
    snapshot.incomplete_reasons = vec![SourceIncompleteReason::ObserverEventsLost];
    let reset = producer.emit(&snapshot, &req);
    assert!(reset.is_reset());
    client.apply(&reset).unwrap();
    assert_eq!(reset.completeness(), Completeness::Incomplete);
    assert_eq!(client.base_revision(), None);
}

#[test]
fn partial_reset_disables_delta_base_until_complete_recovery() {
    let scope = ScopeKey::new("partial-recovery", 900, 77);
    let (s1, mut s2) = build_four_button_snapshots(&scope);
    s2.partial = true;
    s2.incomplete_reasons = vec![SourceIncompleteReason::AxTruncated];

    let mut s3 = s1.clone();
    s3.base_revision = Some(2);
    s3.revision = 3;

    let mut producer = CompactContextProducer::default();
    let req = ProjectionRequest::default();
    let u1 = producer.emit(&s1, &req);
    let u2 = producer.emit(&s2, &req);
    let u3 = producer.emit(&s3, &req);

    assert!(u2.is_reset());
    assert_eq!(u2.completeness(), Completeness::Incomplete);
    // Because rev 2 was incomplete, rev 3 MUST also be a full Reset even though
    // `s3.base_revision` pointed to 2.
    assert!(u3.is_reset());
    assert_eq!(u3.base_revision(), None);

    let mut client = CompactContextClient::new(scope.clone());
    client.apply(&u1).unwrap();
    client.apply(&u2).unwrap();
    assert_eq!(client.base_revision(), None);
    assert!(matches!(
        client.resolve(&scope, 2, &ScopedControlId::new(&scope, 4)),
        Err(ResolveError::IncompleteProjection)
    ));
    client.apply(&u3).unwrap();
    assert_eq!(client.base_revision(), Some(3));
}

#[test]
fn offline_choice_benchmark_suite_passes_all_scenarios_and_negative_controls() {
    let iterations = std::env::var("SKY_CUA_COMPACT_BENCH_ITERS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    let report = run_offline_benchmark(iterations);
    assert_eq!(report.scenarios.len(), 8);
    for scenario in &report.scenarios {
        assert!(
            scenario.passed,
            "scenario {} failed: {:?}",
            scenario.scenario, scenario
        );
        assert_eq!(
            scenario.wrong_choices, 0,
            "scenario {} had wrong choices",
            scenario.scenario
        );
        assert!(
            scenario.reconstructed_matches_full,
            "scenario {} reconstruction mismatch",
            scenario.scenario
        );
        assert!(
            scenario.compact_full_bytes <= DEFAULT_MAX_RESPONSE_BYTES,
            "scenario {} exceeded 32 KiB limit: {} bytes",
            scenario.scenario,
            scenario.compact_full_bytes
        );
    }
    assert!(
        report.over_pruned_negative_control.passed,
        "over-pruned negative control failed: {:?}",
        report.over_pruned_negative_control
    );
    assert!(
        report.forced_fault_checks.all_passed,
        "forced fault checks failed: {:?}",
        report.forced_fault_checks
    );

    // Ensure protected sentinel never leaks into the benchmark report itself.
    let report_json = serde_json::to_string_pretty(&report).unwrap();
    assert!(!report_json.contains(PROTECTED_SENTINEL));

    // Also verify default budget stays well within full JSON for the 240-row Finder list.
    let finder = report
        .scenarios
        .iter()
        .find(|s| s.scenario == "large_finder_list")
        .unwrap();
    assert!(finder.compact_full_bytes < finder.full_json_bytes);
    assert!(finder.compact_delta_bytes.unwrap() < finder.compact_full_bytes);

    if let Ok(path) = std::env::var("SKY_CUA_COMPACT_BENCH_OUT") {
        std::fs::write(&path, &report_json).expect("write offline benchmark report");
    }
}

#[test]
fn compact_payloads_grant_no_action_authority_and_never_emit_backend_refs() {
    let scope = ScopeKey::new("no-auth", 903, 80);
    let (mut s1, mut s2) = build_four_button_snapshots(&scope);
    // Even if upstream ElementNodes carried backend_ref strings, compact
    // projections and deltas must NEVER expose them.
    for node in s1.nodes.iter_mut().chain(s2.nodes.iter_mut()) {
        node.data.backend_ref = Some(format!("ax:pid=903;gen=1;idx={}", node.data.element_index));
    }
    let mut producer = CompactContextProducer::default();
    let req = ProjectionRequest::default();
    let u1 = producer.emit(&s1, &req);
    let u2 = producer.emit(&s2, &req);

    for encoded in [
        serde_json::to_string(&u1).unwrap(),
        serde_json::to_string(&u2).unwrap(),
    ] {
        assert!(!encoded.contains("backend_ref"));
        assert!(!encoded.contains("ax:pid="));
        assert!(encoded.contains("\"authority\":\"read_only_context\""));
        assert!(encoded.contains("\"untrusted_ui_data\":true"));
    }

    if let Ok(path) = std::env::var("SKY_CUA_COMPACT_EXAMPLES_OUT") {
        let bundle = serde_json::json!({
            "full_reset": u1,
            "incremental_delta": u2,
        });
        std::fs::write(&path, serde_json::to_string_pretty(&bundle).unwrap())
            .expect("write sanitized examples");
    }
}

#[test]
fn traversal_cap_marks_omissions_and_protects_against_unbounded_walks() {
    let scope = ScopeKey::new("traversal-cap", 901, 78);
    let (s1, _) = build_finder_list_snapshots(&scope);
    let budget = CompactContextBudget {
        max_traversal_nodes: 20,
        max_elements: 64,
        ..CompactContextBudget::default()
    };
    let map = project_snapshot(&s1, &ProjectionRequest::default(), &budget);
    assert_eq!(map.omissions.omitted_by_traversal_cap, s1.nodes.len() - 20);
    assert!(
        map.omissions
            .incomplete_reasons
            .contains(&SourceIncompleteReason::TraversalCapTruncated)
    );
    assert_eq!(map.completeness, Completeness::Bounded);
}

#[test]
fn protected_text_redacts_even_with_non_empty_raw_value_and_text() {
    let scope = ScopeKey::new("prot-direct", 902, 79);
    let mut eq = build_equal_labels_snapshot(&scope);
    let mut field = make_node(
        50,
        Some(1),
        eq.nodes.len(),
        Some(0),
        "text",
        Some("API Key"),
        Some("ax_role=AXTextField subrole=AXSecureTextField"),
        &["focus"],
        &["ax", "enabled"],
        Some((120.0, 260.0, 200.0, 28.0)),
    );
    field.data.value = Some(PROTECTED_SENTINEL.to_string());
    field.data.text = Some(ElementTextReadback {
        character_count: 35,
        caret_offset: Some(10),
        content: Some(PROTECTED_SENTINEL.to_string()),
        content_suppressed: false,
        truncated: false,
        selections: vec![],
    });
    eq.nodes.push(field);
    let map = project_snapshot(
        &eq,
        &ProjectionRequest::default(),
        &CompactContextBudget::default(),
    );
    let encoded = serde_json::to_string(&map).unwrap();
    assert!(!encoded.contains(PROTECTED_SENTINEL));
    let key_ctrl = map
        .controls
        .iter()
        .find(|c| c.label.as_deref() == Some("API Key"))
        .unwrap();
    assert!(key_ctrl.state.protected);
    assert!(key_ctrl.value.is_none());
    assert!(key_ctrl.text.as_ref().unwrap().content_suppressed);
    assert!(key_ctrl.text.as_ref().unwrap().preview.is_none());
}

#[test]
fn s1_reused_ancestry_identifier_only_and_truncated_label_never_claim_uniqueness() {
    let scope = ScopeKey::new("s1-uniq", 910, 81);
    let wb = crate::coords::desktop_rect(0.0, 0.0, 600.0, 500.0);

    // Case 1: Two "Remove" buttons inside the SAME "Files" group, separated by
    // enough filler items that max_elements=4 omits the second one.
    let mut nodes = vec![
        make_node(
            1,
            None,
            0,
            None,
            "window",
            Some("Files App"),
            Some("ax_role=AXWindow"),
            &[],
            &["ax", "enabled"],
            Some((0.0, 0.0, 600.0, 500.0)),
        ),
        make_node(
            2,
            Some(1),
            1,
            Some(0),
            "group",
            Some("Files"),
            Some("ax_role=AXGroup"),
            &[],
            &["ax", "enabled"],
            Some((10.0, 10.0, 580.0, 480.0)),
        ),
        make_node(
            3,
            Some(2),
            2,
            Some(1),
            "button",
            Some("Remove"),
            Some("ax_role=AXButton identifier=rm-a"),
            &["click"],
            &["ax", "enabled", "focused"],
            Some((20.0, 20.0, 80.0, 30.0)),
        ),
    ];
    for i in 0..8usize {
        let name = format!("Row {i}");
        nodes.push(make_node(
            10 + i as u64,
            Some(2),
            nodes.len(),
            Some(1),
            "button",
            Some(&name),
            Some("ax_role=AXButton"),
            &["click"],
            &["ax", "enabled"],
            Some((20.0, 60.0 + i as f64 * 32.0, 80.0, 28.0)),
        ));
    }
    nodes.push(make_node(
        99,
        Some(2),
        nodes.len(),
        Some(1),
        "button",
        Some("Remove"),
        Some("ax_role=AXButton identifier=rm-b"),
        &["click"],
        &["ax", "enabled", "offscreen"],
        Some((20.0, 900.0, 80.0, 30.0)),
    ));

    let snapshot = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 1,
        window_title: Some("Files App".into()),
        window_bounds: Some(wb.clone()),
        nodes,
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 30,
    };

    // Ancestry "Files" is shared by BOTH "Remove" buttons: must stop at 4 and 64.
    let files_query = ControlQuery::by_label("button", "Remove").with_ancestry("Files");
    for max_elements in [64, 4] {
        let budget = CompactContextBudget {
            max_elements,
            ..CompactContextBudget::default()
        };
        let map = project_snapshot(&snapshot, &ProjectionRequest::default(), &budget);
        let choice = decide_target(&map, &files_query, &scope, Some(1));
        assert!(
            matches!(choice, TargetDecision::StopForDisambiguation { .. }),
            "shared ancestry 'Files' at max_elements={max_elements}: {choice:?}"
        );
    }

    // Distinct identifier "rm-a" IS proven unique even at max_elements=4.
    let unique_id_budget = CompactContextBudget {
        max_elements: 4,
        ..CompactContextBudget::default()
    };
    let map4 = project_snapshot(&snapshot, &ProjectionRequest::default(), &unique_id_budget);
    assert!(matches!(
        decide_target(
            &map4,
            &ControlQuery::by_label("button", "Remove").with_identifier("rm-a"),
            &scope,
            Some(1),
        ),
        TargetDecision::UseControl { .. }
    ));

    // Case 2: Identifier-only reuse across DIFFERENT labels when second is omitted.
    let mut id_only = snapshot.clone();
    id_only.nodes[2].data.name = Some("Open".into());
    id_only.nodes[2].data.description = Some("ax_role=AXButton identifier=shared-id".into());
    id_only.nodes.last_mut().unwrap().data.name = Some("Close".into());
    id_only.nodes.last_mut().unwrap().data.description =
        Some("ax_role=AXButton identifier=shared-id".into());
    let id_only_query = ControlQuery {
        role: Some("button".into()),
        identifier: Some("shared-id".into()),
        ..ControlQuery::default()
    };
    for max_elements in [64, 4] {
        let budget = CompactContextBudget {
            max_elements,
            ..CompactContextBudget::default()
        };
        let map = project_snapshot(&id_only, &ProjectionRequest::default(), &budget);
        let choice = decide_target(&map, &id_only_query, &scope, Some(1));
        assert!(
            matches!(choice, TargetDecision::StopForDisambiguation { .. }),
            "identifier-only reuse at max_elements={max_elements}: {choice:?}"
        );
    }

    // Case 3: Label truncation refuses UseControl and requests detail instead.
    let long_label = format!("Export {}", "x".repeat(200));
    let trunc_snapshot = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 1,
        window_title: Some("Truncated".into()),
        window_bounds: Some(wb),
        nodes: vec![
            make_node(
                1,
                None,
                0,
                None,
                "window",
                Some("Truncated"),
                Some("ax_role=AXWindow"),
                &[],
                &["ax", "enabled"],
                Some((0.0, 0.0, 600.0, 500.0)),
            ),
            make_node(
                2,
                Some(1),
                1,
                Some(0),
                "button",
                Some(&long_label),
                Some("ax_role=AXButton identifier=exp"),
                &["click"],
                &["ax", "enabled"],
                Some((20.0, 20.0, 120.0, 32.0)),
            ),
        ],
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 6,
    };
    let trunc_map = project_snapshot(
        &trunc_snapshot,
        &ProjectionRequest::default(),
        &CompactContextBudget::default(),
    );
    let emitted_label = trunc_map.controls[0].label.clone().unwrap();
    assert!(trunc_map.controls[0].label_truncated);
    let choice = decide_target(
        &trunc_map,
        &ControlQuery::by_label("button", emitted_label),
        &scope,
        Some(1),
    );
    assert!(matches!(
        choice,
        TargetDecision::RequestDetail {
            reason: DetailReason::TruncatedLabelOrValue,
            ..
        }
    ));
}

#[test]
fn s3_and_n4_popover_uses_own_surface_bounds_and_scroll_container_clips_inner_controls() {
    let scope = ScopeKey::new("s3-popover", 911, 82);
    let parent_wb = crate::coords::desktop_rect(100.0, 100.0, 400.0, 300.0);
    // Popover lives entirely to the right of the parent window (x=540..780).
    let popover_bounds = (540.0, 120.0, 240.0, 180.0);

    let snapshot = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 1,
        window_title: Some("Host Window".into()),
        window_bounds: Some(parent_wb.clone()),
        nodes: vec![
            make_node(
                1,
                None,
                0,
                None,
                "window",
                Some("Host Window"),
                Some("ax_role=AXWindow"),
                &[],
                &["ax", "enabled"],
                Some((parent_wb.x, parent_wb.y, parent_wb.width, parent_wb.height)),
            ),
            make_node(
                2,
                Some(1),
                1,
                Some(0),
                "popover",
                Some("Inspector"),
                Some("ax_role=AXPopover"),
                &[],
                &["ax", "enabled"],
                Some(popover_bounds),
            ),
            // Visible inside the popover, even though outside parent_wb!
            make_node(
                3,
                Some(2),
                2,
                Some(1),
                "button",
                Some("Confirm"),
                Some("ax_role=AXButton identifier=pop-confirm"),
                &["click"],
                &["ax", "enabled"],
                Some((560.0, 200.0, 100.0, 32.0)),
            ),
            // Off-screen relative to the popover itself.
            make_node(
                4,
                Some(2),
                3,
                Some(1),
                "button",
                Some("PopHidden"),
                Some("ax_role=AXButton identifier=pop-hidden"),
                &["click"],
                &["ax", "enabled"],
                Some((560.0, 500.0, 100.0, 32.0)),
            ),
            // Inner scroll pane inside main window clipping a child button (N4).
            make_node(
                5,
                Some(1),
                4,
                Some(0),
                "pane",
                Some("Scroll"),
                Some("ax_role=AXScrollArea"),
                &[],
                &["ax", "enabled"],
                Some((120.0, 140.0, 200.0, 100.0)),
            ),
            make_node(
                6,
                Some(5),
                5,
                Some(4),
                "button",
                Some("InnerClipped"),
                Some("ax_role=AXButton"),
                &["click"],
                &["ax", "enabled"],
                // Inside window (y=220..260 vs 100..400), but clipped by Scroll pane (140..240)!
                Some((130.0, 220.0, 100.0, 40.0)),
            ),
            make_node(
                7,
                Some(5),
                6,
                Some(4),
                "button",
                Some("InnerScrolledOut"),
                Some("ax_role=AXButton"),
                &["click"],
                &["ax", "enabled"],
                // Inside window (y=280..310), but completely outside Scroll pane (140..240)!
                Some((130.0, 280.0, 100.0, 30.0)),
            ),
        ],
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 20,
    };

    let map = project_snapshot(
        &snapshot,
        &ProjectionRequest::default(),
        &CompactContextBudget::default(),
    );

    // Popover button outside parent window is on-screen & actionable.
    let confirm = map
        .controls
        .iter()
        .find(|c| c.label.as_deref() == Some("Confirm"))
        .unwrap();
    assert!(!confirm.state.offscreen && !confirm.state.clipped);
    assert!(matches!(
        decide_target(
            &map,
            &ControlQuery::by_label("button", "Confirm"),
            &scope,
            Some(1)
        ),
        TargetDecision::UseControl { .. }
    ));

    // Off-screen popover button returns the POPOVER bounds as crop_bounds, not parent window!
    let pop_hidden_choice = decide_target(
        &map,
        &ControlQuery::by_label("button", "PopHidden"),
        &scope,
        Some(1),
    );
    match pop_hidden_choice {
        TargetDecision::RequestScopedImage {
            reason: ImageFallbackReason::OffscreenControl,
            crop_bounds: Some(bounds),
            ..
        } => {
            assert_eq!(bounds.x, popover_bounds.0);
            assert_eq!(bounds.y, popover_bounds.1);
            assert_eq!(bounds.w, popover_bounds.2);
            assert_eq!(bounds.h, popover_bounds.3);
        }
        other => panic!("expected popover crop bounds for PopHidden, got {other:?}"),
    }

    // Inner scroll-container clipping & off-screen detection (N4).
    let inner_clipped = map
        .controls
        .iter()
        .find(|c| c.label.as_deref() == Some("InnerClipped"))
        .unwrap();
    assert!(inner_clipped.state.clipped && !inner_clipped.state.offscreen);
    let inner_scrolled = map
        .controls
        .iter()
        .find(|c| c.label.as_deref() == Some("InnerScrolledOut"))
        .unwrap();
    assert!(inner_scrolled.state.offscreen);
}

#[test]
fn s4_permanent_caps_escalate_to_scoped_image_while_transient_gaps_request_resync() {
    let scope = ScopeKey::new("s4-caps", 912, 83);
    let (s1, _) = build_finder_list_snapshots(&scope);

    // 1. Permanent AX truncation -> RequestScopedImage(TruncatedSurface), NOT RequestResync.
    let mut ax_trunc = s1.clone();
    ax_trunc.partial = true;
    ax_trunc.incomplete_reasons = vec![SourceIncompleteReason::AxTruncated];
    let trunc_map = project_snapshot(
        &ax_trunc,
        &ProjectionRequest::default(),
        &CompactContextBudget::default(),
    );
    assert!(matches!(
        decide_target(
            &trunc_map,
            &ControlQuery::by_label("tree_item", "Project-012.txt"),
            &scope,
            Some(10),
        ),
        TargetDecision::RequestScopedImage {
            reason: ImageFallbackReason::TruncatedSurface,
            ..
        }
    ));

    // 2. Permanent element-cap omission -> RequestScopedImage(OmittedByBudget), NOT RequestResync.
    let bounded_map = project_snapshot(
        &s1,
        &ProjectionRequest::default(),
        &CompactContextBudget {
            max_elements: 16,
            ..CompactContextBudget::default()
        },
    );
    assert!(matches!(
        decide_target(
            &bounded_map,
            &ControlQuery::by_label("tree_item", "Project-239.txt"),
            &scope,
            Some(10),
        ),
        TargetDecision::RequestScopedImage {
            reason: ImageFallbackReason::OmittedByBudget,
            ..
        }
    ));

    // 3. Permanent response-budget truncation -> RequestScopedImage(TruncatedSurface).
    let resp_trunc_map = project_snapshot(
        &s1,
        &ProjectionRequest::default(),
        &CompactContextBudget {
            max_response_bytes: 2048,
            ..CompactContextBudget::default()
        },
    );
    assert!(resp_trunc_map.omissions.response_truncated);
    assert!(
        serde_json::to_string(&CompactContextUpdate::Reset(resp_trunc_map.clone()))
            .unwrap()
            .len()
            <= 2048
    );
    assert!(matches!(
        decide_target(
            &resp_trunc_map,
            &ControlQuery::by_label("button", "Back"),
            &scope,
            Some(10),
        ),
        TargetDecision::RequestScopedImage {
            reason: ImageFallbackReason::TruncatedSurface,
            ..
        }
    ));

    // 4. Permanent traversal cap -> RequestScopedImage(OmittedByBudget).
    let trav_map = project_snapshot(
        &s1,
        &ProjectionRequest::default(),
        &CompactContextBudget {
            max_traversal_nodes: 20,
            ..CompactContextBudget::default()
        },
    );
    assert!(matches!(
        decide_target(
            &trav_map,
            &ControlQuery::by_label("button", "Back"),
            &scope,
            Some(10),
        ),
        TargetDecision::RequestScopedImage {
            reason: ImageFallbackReason::OmittedByBudget,
            ..
        }
    ));

    // 5. Transient timeout / lost observer events -> MUST still RequestResync.
    for reason in [
        SourceIncompleteReason::AxTimedOut,
        SourceIncompleteReason::ObserverEventsLost,
    ] {
        let mut transient = s1.clone();
        transient.partial = true;
        transient.incomplete_reasons = vec![reason];
        let map = project_snapshot(
            &transient,
            &ProjectionRequest::default(),
            &CompactContextBudget::default(),
        );
        assert!(matches!(
            decide_target(
                &map,
                &ControlQuery::by_label("button", "Back"),
                &scope,
                Some(10)
            ),
            TargetDecision::RequestResync {
                reason: ResyncReason::IncompleteObservation,
                ..
            }
        ));
    }
}

#[test]
fn s5_unique_label_preserves_identifier_and_truncated_identifier_cannot_prove_uniqueness() {
    let scope = ScopeKey::new("s5-id", 913, 84);
    let wb = crate::coords::desktop_rect(0.0, 0.0, 500.0, 400.0);
    let long_id = format!("id-{}", "k".repeat(200));
    let snapshot = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 1,
        window_title: Some("Form".into()),
        window_bounds: Some(wb),
        nodes: vec![
            make_node(
                1,
                None,
                0,
                None,
                "window",
                Some("Form"),
                Some("ax_role=AXWindow"),
                &[],
                &["ax", "enabled"],
                Some((0.0, 0.0, 500.0, 400.0)),
            ),
            make_node(
                2,
                Some(1),
                1,
                Some(0),
                "button",
                Some("Submit"),
                Some("ax_role=AXButton identifier=submit-primary"),
                &["click"],
                &["ax", "enabled"],
                Some((20.0, 20.0, 100.0, 32.0)),
            ),
            make_node(
                3,
                Some(1),
                2,
                Some(0),
                "button",
                Some("LongIdBtn"),
                Some(&format!("ax_role=AXButton identifier={long_id}")),
                &["click"],
                &["ax", "enabled"],
                Some((20.0, 70.0, 100.0, 32.0)),
            ),
        ],
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 9,
    };

    let map = project_snapshot(
        &snapshot,
        &ProjectionRequest::default(),
        &CompactContextBudget::default(),
    );
    // Unique-name button preserves its exact identifier and resolves cleanly.
    let submit_choice = decide_target(
        &map,
        &ControlQuery::by_label("button", "Submit").with_identifier("submit-primary"),
        &scope,
        Some(1),
    );
    assert!(matches!(submit_choice, TargetDecision::UseControl { .. }));

    // Truncated identifier is marked `identifier_truncated = true` and cannot prove uniqueness.
    let long_ctrl = map
        .controls
        .iter()
        .find(|c| c.label.as_deref() == Some("LongIdBtn"))
        .unwrap();
    assert!(long_ctrl.disambiguation.identifier_truncated);
    let emitted_id = long_ctrl.disambiguation.identifier.clone().unwrap();
    let trunc_id_choice = decide_target(
        &map,
        &ControlQuery::by_label("button", "LongIdBtn").with_identifier(emitted_id),
        &scope,
        Some(1),
    );
    assert!(matches!(
        trunc_id_choice,
        TargetDecision::StopForDisambiguation {
            reason: DisambiguationReason::TruncatedDisambiguator,
            ..
        }
    ));
}

#[test]
fn s6_root_window_focus_raise_and_chrome_do_not_hijack_focus_or_hide_sparse_canvas() {
    let scope = ScopeKey::new("s6-chrome", 914, 85);
    let wb = crate::coords::desktop_rect(0.0, 0.0, 640.0, 480.0);

    // 1. Canvas window with AXWindow(raise, focused) + Close/Minimize/Zoom chrome.
    let canvas_snap = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 1,
        window_title: Some("Canvas App".into()),
        window_bounds: Some(wb.clone()),
        nodes: vec![
            make_node(
                1,
                None,
                0,
                None,
                "window",
                Some("Canvas App"),
                Some("ax_role=AXWindow subrole=AXStandardWindow"),
                &["raise"],
                &["ax", "enabled", "focused"],
                Some((0.0, 0.0, 640.0, 480.0)),
            ),
            make_node(
                2,
                Some(1),
                1,
                Some(0),
                "button",
                Some("Close"),
                Some("ax_role=AXButton subrole=AXCloseButton"),
                &["click", "activate"],
                &["ax", "enabled"],
                Some((12.0, 8.0, 14.0, 14.0)),
            ),
            make_node(
                3,
                Some(1),
                2,
                Some(0),
                "button",
                Some("Minimize"),
                Some("ax_role=AXButton subrole=AXMinimizeButton"),
                &["click", "activate"],
                &["ax", "enabled"],
                Some((32.0, 8.0, 14.0, 14.0)),
            ),
            make_node(
                4,
                Some(1),
                3,
                Some(0),
                "canvas",
                None,
                Some("ax_role=AXCanvas"),
                &[],
                &["ax", "enabled"],
                Some((0.0, 32.0, 640.0, 448.0)),
            ),
        ],
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 12,
    };
    let canvas_map = project_snapshot(
        &canvas_snap,
        &ProjectionRequest::default(),
        &CompactContextBudget::default(),
    );
    assert!(canvas_map.surface_signals.sparse_ax);
    assert!(!canvas_map.controls.iter().any(|c| c.role == "window"));
    assert!(matches!(
        decide_target(
            &canvas_map,
            &ControlQuery::by_label("button", "Draw"),
            &scope,
            Some(1),
        ),
        TargetDecision::RequestScopedImage {
            reason: ImageFallbackReason::AxPoorCanvas,
            ..
        }
    ));

    // 2. Root window with `focused` does not steal `focus_id` from a genuinely focused inner field.
    let focused_snap = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 2,
        window_title: Some("Editor".into()),
        window_bounds: Some(wb),
        nodes: vec![
            make_node(
                1,
                None,
                0,
                None,
                "window",
                Some("Editor"),
                Some("ax_role=AXWindow"),
                &["raise"],
                &["ax", "enabled", "focused"],
                Some((0.0, 0.0, 640.0, 480.0)),
            ),
            make_node(
                2,
                Some(1),
                1,
                Some(0),
                "button",
                Some("Save"),
                Some("ax_role=AXButton"),
                &["click"],
                &["ax", "enabled", "focused"],
                Some((20.0, 50.0, 80.0, 30.0)),
            ),
        ],
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 6,
    };
    let focused_map = project_snapshot(
        &focused_snap,
        &ProjectionRequest::default(),
        &CompactContextBudget::default(),
    );
    assert_eq!(focused_map.focus_id, Some(ScopedControlId::new(&scope, 2)));
}

#[test]
fn s7_unrefreshed_control_in_partial_pull_requests_targeted_refresh_before_use() {
    let scope = ScopeKey::new("s7-partial-refresh", 915, 86);
    let (s1, s2) = build_four_button_snapshots(&scope);
    // In s2, refreshed_ids = Some([2, 4, 6]) (Result, "7", "%").
    // Button "+" (node 8) was NOT refreshed in this pull.
    let mut producer = CompactContextProducer::default();
    let req = ProjectionRequest::default();
    let u1 = producer.emit(&s1, &req);
    let u2 = producer.emit(&s2, &req);

    let mut client = CompactContextClient::new(scope.clone());
    client.apply(&u1).unwrap();
    client.apply(&u2).unwrap();

    // Refreshed button "7" (node 4) CAN be used immediately.
    assert!(matches!(
        decide_target(
            client.current().unwrap(),
            &ControlQuery::by_label("button", "7").with_action("click"),
            &scope,
            Some(2),
        ),
        TargetDecision::UseControl { .. }
    ));

    // Unrefreshed button "+" (node 8) MUST NOT return UseControl; must request
    // a targeted refresh of node 8!
    let plus_id = ScopedControlId::new(&scope, 8);
    let plus_decision = decide_target(
        client.current().unwrap(),
        &ControlQuery::by_label("button", "+").with_action("click"),
        &scope,
        Some(2),
    );
    assert_eq!(
        plus_decision,
        TargetDecision::RequestResync {
            reason: ResyncReason::TargetNotRefreshed,
            target_id: Some(plus_id.clone()),
        }
    );

    // After a targeted refresh that includes node 8 (rev 3), "+" resolves cleanly!
    let mut s3 = s2.clone();
    s3.base_revision = Some(2);
    s3.revision = 3;
    s3.refreshed_ids = Some(vec![8]);
    let u3 = producer.emit(
        &s3,
        &ProjectionRequest {
            target_id: Some(8),
            focus_id: None,
        },
    );
    client.apply(&u3).unwrap();
    assert!(matches!(
        decide_target(
            client.current().unwrap(),
            &ControlQuery::by_label("button", "+").with_action("click"),
            &scope,
            Some(3),
        ),
        TargetDecision::UseControl { ref id, .. } if id == &plus_id
    ));
}

#[test]
fn open_menu_prioritized_with_explicit_layer_markers_in_crowded_window() {
    let scope = ScopeKey::new("open-menu-priority", 701, 41);
    let (mut s1, _) = build_finder_list_snapshots(&scope);

    // Attach an open context menu at the end of the 240-row tree, extending
    // past the right edge of the window frame (window is 100..900 x 80..680).
    let menu_id = 9500;
    let menu_bounds = (840.0, 200.0, 200.0, 120.0);
    let menu_idx = s1.nodes.len();
    s1.nodes.push(make_node(
        menu_id,
        Some(1),
        menu_idx,
        Some(0),
        "menu",
        None,
        Some("ax_role=AXMenu"),
        &["cancel"],
        &["ax", "enabled"],
        Some(menu_bounds),
    ));
    for (offset, label) in ["Menu Copy", "Menu Duplicate", "Delete"].iter().enumerate() {
        s1.nodes.push(make_node(
            9501 + offset as u64,
            Some(menu_id),
            s1.nodes.len(),
            Some(menu_idx),
            "menu_item",
            Some(label),
            Some("ax_role=AXMenuItem"),
            &["click", "activate", "select", "cancel", "pick"],
            &["ax", "enabled"],
            Some((844.0, 206.0 + offset as f64 * 28.0, 192.0, 24.0)),
        ));
    }
    // Off-screen menu item outside the menu bounds itself.
    s1.nodes.push(make_node(
        9599,
        Some(menu_id),
        s1.nodes.len(),
        Some(menu_idx),
        "menu_item",
        Some("Scrolled Out Menu Item"),
        Some("ax_role=AXMenuItem"),
        &["click", "activate"],
        &["ax", "enabled"],
        Some((844.0, 500.0, 192.0, 24.0)),
    ));

    let budget = CompactContextBudget {
        max_elements: 16,
        max_neighbors: 2,
        ..CompactContextBudget::default()
    };
    let map = project_snapshot(&s1, &ProjectionRequest::default(), &budget);
    assert_eq!(map.completeness, Completeness::Bounded);
    assert!(map.surface_signals.has_active_menu);
    assert!(!map.surface_signals.has_active_dialog);
    assert_eq!(map.active_menus.len(), 1);
    assert!(map.active_dialogs.is_empty());

    // All visible open-menu controls survive and carry ControlLayer::Menu.
    for label in ["Menu Copy", "Menu Duplicate", "Delete"] {
        let item = map
            .controls
            .iter()
            .find(|c| c.role == "menu_item" && c.label.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("open menu item {label} missing from bounded map"));
        assert_eq!(item.layer, ControlLayer::Menu);
        assert!(
            !item.state.offscreen && !item.state.clipped,
            "visible menu item protruding past window edge must be clipped to menu bounds: {item:?}"
        );
        assert!(
            item.ancestry.iter().any(|step| step.role == "menu"),
            "menu item should preserve its menu container in ancestry: {:?}",
            item.ancestry
        );
    }

    // Background controls explicitly carry ControlLayer::Window.
    let focused_row = map
        .controls
        .iter()
        .find(|c| c.label.as_deref() == Some("Project-012.txt"))
        .expect("focused row missing");
    assert_eq!(focused_row.layer, ControlLayer::Window);

    // Every serialized control explicitly emits its `layer` field.
    let encoded = serde_json::to_value(&map).unwrap();
    for control in encoded["controls"].as_array().unwrap() {
        assert!(
            matches!(
                control.get("layer").and_then(|v| v.as_str()),
                Some("window" | "dialog" | "popover" | "menu")
            ),
            "missing explicit layer field on serialized control: {control}"
        );
    }

    // Off-screen item inside menu returns menu bounds (not window bounds) when kept.
    let targeted_map = project_snapshot(
        &s1,
        &ProjectionRequest {
            target_id: Some(9599),
            focus_id: None,
        },
        &budget,
    );
    match decide_target(
        &targeted_map,
        &ControlQuery::by_label("menu_item", "Scrolled Out Menu Item")
            .with_layer(ControlLayer::Menu),
        &scope,
        Some(targeted_map.revision),
    ) {
        TargetDecision::RequestScopedImage {
            reason: ImageFallbackReason::OffscreenControl,
            crop_bounds: Some(bounds),
            ..
        } => {
            assert_eq!(bounds.x, menu_bounds.0);
            assert_eq!(bounds.y, menu_bounds.1);
            assert_eq!(bounds.w, menu_bounds.2);
            assert_eq!(bounds.h, menu_bounds.3);
        }
        other => panic!("expected menu crop_bounds for off-screen menu item, got {other:?}"),
    }
}

#[test]
fn permanent_menu_bar_and_closed_menus_are_ignored_as_overlays() {
    let scope = ScopeKey::new("closed-menus-ignored", 702, 42);
    let wb = crate::coords::desktop_rect(0.0, 0.0, 600.0, 400.0);
    let snapshot = SourceSnapshot {
        scope: scope.clone(),
        base_revision: None,
        revision: 1,
        window_title: Some("Menu Bar Test".into()),
        window_bounds: Some(wb.clone()),
        nodes: vec![
            make_node(
                1,
                None,
                0,
                None,
                "window",
                Some("Menu Bar Test"),
                Some("ax_role=AXWindow"),
                &[],
                &["ax", "enabled"],
                Some((0.0, 0.0, 600.0, 400.0)),
            ),
            // Permanent app menu bar with a File menu inside it.
            make_node(
                2,
                Some(1),
                1,
                Some(0),
                "menu_bar",
                None,
                Some("ax_role=AXMenuBar"),
                &[],
                &["ax", "enabled"],
                Some((0.0, 0.0, 600.0, 24.0)),
            ),
            make_node(
                3,
                Some(2),
                2,
                Some(1),
                "menu_item",
                Some("File"),
                Some("ax_role=AXMenuBarItem"),
                &["click"],
                &["ax", "enabled"],
                Some((10.0, 0.0, 40.0, 24.0)),
            ),
            make_node(
                4,
                Some(3),
                3,
                Some(2),
                "menu",
                Some("File"),
                Some("ax_role=AXMenu"),
                &[],
                &["ax", "enabled"],
                Some((10.0, 24.0, 140.0, 60.0)),
            ),
            make_node(
                5,
                Some(4),
                4,
                Some(3),
                "menu_item",
                Some("Bar Quit"),
                Some("ax_role=AXMenuItem"),
                &["click"],
                &["ax", "enabled"],
                Some((10.0, 24.0, 140.0, 24.0)),
            ),
            // Collapsed pop-up button whose child menu is closed.
            make_node(
                6,
                Some(1),
                5,
                Some(0),
                "combo_box",
                Some("Choice"),
                Some("ax_role=AXPopUpButton"),
                &["click", "expand"],
                &["ax", "enabled", "collapsed"],
                Some((20.0, 60.0, 120.0, 28.0)),
            ),
            make_node(
                7,
                Some(6),
                6,
                Some(5),
                "menu",
                None,
                Some("ax_role=AXMenu"),
                &[],
                &["ax", "enabled"],
                Some((20.0, 88.0, 120.0, 60.0)),
            ),
            make_node(
                8,
                Some(7),
                7,
                Some(6),
                "menu_item",
                Some("Closed Option"),
                Some("ax_role=AXMenuItem"),
                &["click"],
                &["ax", "enabled"],
                Some((20.0, 88.0, 120.0, 24.0)),
            ),
            // Zero-area closed menu attached directly to window.
            make_node(
                9,
                Some(1),
                8,
                Some(0),
                "menu",
                None,
                Some("ax_role=AXMenu"),
                &[],
                &["ax", "enabled"],
                Some((0.0, 0.0, 0.0, 0.0)),
            ),
            // Real content button.
            make_node(
                10,
                Some(1),
                9,
                Some(0),
                "button",
                Some("Save"),
                Some("ax_role=AXButton"),
                &["click"],
                &["ax", "enabled"],
                Some((20.0, 140.0, 100.0, 32.0)),
            ),
        ],
        partial: false,
        incomplete_reasons: Vec::new(),
        refreshed_ids: None,
        ax_round_trips: 10,
    };

    let map = project_snapshot(
        &snapshot,
        &ProjectionRequest::default(),
        &CompactContextBudget::default(),
    );
    assert!(!map.surface_signals.has_active_menu);
    assert!(!map.surface_signals.has_active_dialog);
    assert!(map.active_menus.is_empty());
    assert!(map.active_dialogs.is_empty());
    assert!(
        map.controls
            .iter()
            .all(|control| control.layer == ControlLayer::Window),
        "menu bar and closed menus must stay on window layer: {:?}",
        map.controls
            .iter()
            .map(|c| (&c.role, &c.label, c.layer))
            .collect::<Vec<_>>()
    );
}

#[test]
fn stacked_overlays_rank_topmost_layer_first_and_tag_each_layer() {
    let scope = ScopeKey::new("stacked-overlays", 703, 43);
    let (mut s1, _) = build_finder_list_snapshots(&scope);

    // 1. Open dialog with 8 buttons.
    let dialog_id = 9100;
    let dialog_idx = s1.nodes.len();
    s1.nodes.push(make_node(
        dialog_id,
        Some(1),
        dialog_idx,
        Some(0),
        "dialog",
        Some("Preferences"),
        Some("ax_role=AXSheet"),
        &[],
        &["ax", "enabled"],
        Some((140.0, 120.0, 500.0, 360.0)),
    ));
    for i in 0..8 {
        s1.nodes.push(make_node(
            9101 + i as u64,
            Some(dialog_id),
            s1.nodes.len(),
            Some(dialog_idx),
            "button",
            Some(&format!("Dialog Btn {i}")),
            Some("ax_role=AXButton"),
            &["click"],
            &["ax", "enabled"],
            Some((160.0, 150.0 + i as f64 * 34.0, 140.0, 28.0)),
        ));
    }

    // 2. Open popover inside the dialog (depth 2).
    let popover_id = 9200;
    let popover_idx = s1.nodes.len();
    s1.nodes.push(make_node(
        popover_id,
        Some(dialog_id),
        popover_idx,
        Some(dialog_idx),
        "popover",
        Some("Style Popover"),
        Some("ax_role=AXPopover"),
        &[],
        &["ax", "enabled"],
        Some((320.0, 160.0, 220.0, 160.0)),
    ));
    s1.nodes.push(make_node(
        9201,
        Some(popover_id),
        s1.nodes.len(),
        Some(popover_idx),
        "button",
        Some("Popover Action"),
        Some("ax_role=AXButton"),
        &["click"],
        &["ax", "enabled"],
        Some((340.0, 200.0, 160.0, 28.0)),
    ));

    // 3. Open menu inside the popover (depth 3 = topmost!).
    let menu_id = 9300;
    let menu_idx = s1.nodes.len();
    s1.nodes.push(make_node(
        menu_id,
        Some(popover_id),
        menu_idx,
        Some(popover_idx),
        "menu",
        Some("Preset Menu"),
        Some("ax_role=AXMenu"),
        &["cancel"],
        &["ax", "enabled"],
        Some((360.0, 230.0, 180.0, 100.0)),
    ));
    for (offset, label) in ["Compact Preset", "Expanded Preset", "Reset Preset"]
        .iter()
        .enumerate()
    {
        s1.nodes.push(make_node(
            9301 + offset as u64,
            Some(menu_id),
            s1.nodes.len(),
            Some(menu_idx),
            "menu_item",
            Some(label),
            Some("ax_role=AXMenuItem"),
            &["click", "activate", "pick"],
            &["ax", "enabled"],
            Some((364.0, 236.0 + offset as f64 * 26.0, 170.0, 22.0)),
        ));
    }

    // Tight cap of 8 elements: focused anchor (1) + topmost open menu (1 root + 3 items)
    // MUST survive before underlying dialog/popover/window controls!
    let tight = project_snapshot(
        &s1,
        &ProjectionRequest::default(),
        &CompactContextBudget {
            max_elements: 8,
            max_neighbors: 1,
            ..CompactContextBudget::default()
        },
    );
    assert!(tight.surface_signals.has_active_dialog);
    assert!(tight.surface_signals.has_active_menu);
    for label in ["Compact Preset", "Expanded Preset", "Reset Preset"] {
        let item = tight
            .controls
            .iter()
            .find(|c| c.label.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("topmost menu item {label} lost to underlying overlay"));
        assert_eq!(item.layer, ControlLayer::Menu);
    }

    // With slightly wider cap (24 elements), all three overlay layers are tagged distinctly.
    let medium = project_snapshot(
        &s1,
        &ProjectionRequest::default(),
        &CompactContextBudget {
            max_elements: 24,
            max_neighbors: 1,
            ..CompactContextBudget::default()
        },
    );
    assert_eq!(
        medium
            .controls
            .iter()
            .find(|c| c.label.as_deref() == Some("Dialog Btn 0"))
            .unwrap()
            .layer,
        ControlLayer::Dialog
    );
    assert_eq!(
        medium
            .controls
            .iter()
            .find(|c| c.label.as_deref() == Some("Popover Action"))
            .unwrap()
            .layer,
        ControlLayer::Popover
    );
    assert_eq!(
        medium
            .controls
            .iter()
            .find(|c| c.label.as_deref() == Some("Compact Preset"))
            .unwrap()
            .layer,
        ControlLayer::Menu
    );

    // Delta round-trip preserves active_menus and layer markers cleanly.
    let mut producer = CompactContextProducer::new(CompactContextBudget {
        max_elements: 24,
        max_neighbors: 1,
        ..CompactContextBudget::default()
    });
    let mut client = CompactContextClient::new(scope.clone());
    let u1 = producer.emit(&s1, &ProjectionRequest::default());
    client.apply(&u1).unwrap();

    // Dismiss the open menu on rev 2; client reconstruction must match fresh full map.
    let mut s2 = s1.clone();
    s2.base_revision = Some(s1.revision);
    s2.revision = s1.revision + 1;
    s2.nodes.retain(|n| n.id < 9300);
    for (i, node) in s2.nodes.iter_mut().enumerate() {
        node.data.element_index = i;
    }
    let u2 = producer.emit(&s2, &ProjectionRequest::default());
    client.apply(&u2).unwrap();
    let fresh2 = project_snapshot(&s2, &ProjectionRequest::default(), producer.budget());
    assert!(client.current().unwrap().structurally_equivalent(&fresh2));
    assert!(!client.current().unwrap().surface_signals.has_active_menu);
    assert!(client.current().unwrap().active_menus.is_empty());
}

#[test]
fn response_budget_trimming_preserves_menu_over_dialog_and_popover() {
    let scope = ScopeKey::new("budget-stacked-overlays", 704, 44);
    let (mut snap, _) = build_finder_list_snapshots(&scope);
    // Clear focus so focus anchor does not skew overlay-only drop order.
    for node in &mut snap.nodes {
        node.data.state_flags.retain(|f| f != "focused");
    }

    let dialog_id = 8100;
    let dialog_idx = snap.nodes.len();
    snap.nodes.push(make_node(
        dialog_id,
        Some(1),
        dialog_idx,
        Some(0),
        "dialog",
        Some("Confirm Dialog"),
        Some("ax_role=AXSheet"),
        &[],
        &["ax", "enabled"],
        Some((120.0, 100.0, 420.0, 260.0)),
    ));
    for i in 0..8 {
        snap.nodes.push(make_node(
            8101 + i as u64,
            Some(dialog_id),
            snap.nodes.len(),
            Some(dialog_idx),
            "button",
            Some(&format!("Dialog Action Button Number {i:02}")),
            Some("ax_role=AXButton"),
            &["click"],
            &["ax", "enabled"],
            Some((140.0, 140.0 + i as f64 * 24.0, 220.0, 22.0)),
        ));
    }

    let popover_id = 8200;
    let popover_idx = snap.nodes.len();
    snap.nodes.push(make_node(
        popover_id,
        Some(dialog_id),
        popover_idx,
        Some(dialog_idx),
        "popover",
        Some("Inspector Popover"),
        Some("ax_role=AXPopover"),
        &[],
        &["ax", "enabled"],
        Some((320.0, 140.0, 220.0, 180.0)),
    ));
    for i in 0..6 {
        snap.nodes.push(make_node(
            8201 + i as u64,
            Some(popover_id),
            snap.nodes.len(),
            Some(popover_idx),
            "button",
            Some(&format!("Popover Option Button {i:02}")),
            Some("ax_role=AXButton"),
            &["click"],
            &["ax", "enabled"],
            Some((336.0, 160.0 + i as f64 * 24.0, 180.0, 22.0)),
        ));
    }

    let menu_id = 8300;
    let menu_idx = snap.nodes.len();
    snap.nodes.push(make_node(
        menu_id,
        Some(popover_id),
        menu_idx,
        Some(popover_idx),
        "menu",
        Some("Context Menu"),
        Some("ax_role=AXMenu"),
        &["cancel"],
        &["ax", "enabled"],
        Some((360.0, 200.0, 180.0, 110.0)),
    ));
    for (offset, label) in ["Menu Copy", "Menu Duplicate", "Menu Delete"]
        .iter()
        .enumerate()
    {
        snap.nodes.push(make_node(
            8301 + offset as u64,
            Some(menu_id),
            snap.nodes.len(),
            Some(menu_idx),
            "menu_item",
            Some(label),
            Some("ax_role=AXMenuItem"),
            &["click", "activate", "pick"],
            &["ax", "enabled"],
            Some((364.0, 206.0 + offset as f64 * 26.0, 170.0, 22.0)),
        ));
    }

    // Tight byte cap forces Pass 2 (`build_drop_order`) to drop controls.
    let map = project_snapshot(
        &snap,
        &ProjectionRequest::default(),
        &CompactContextBudget {
            max_elements: 64,
            max_response_bytes: 3200,
            ..CompactContextBudget::default()
        },
    );
    assert!(map.omissions.response_truncated);
    assert!(map.omissions.omitted_by_response_budget > 0);
    assert!(
        serde_json::to_string(&map).unwrap().len() <= 3200,
        "serialized map must respect max_response_bytes"
    );
    let mut client = CompactContextClient::new(scope);
    client
        .apply(&CompactContextUpdate::Reset(map.clone()))
        .expect("budget-trimmed map must remain structurally valid");

    // Topmost open menu (root + all three items) must survive while lower-priority
    // dialog/popover/window controls are dropped first.
    for label in ["Menu Copy", "Menu Duplicate", "Menu Delete"] {
        let item = map
            .controls
            .iter()
            .find(|c| c.label.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("menu item {label} was dropped under tight response budget"));
        assert_eq!(item.layer, ControlLayer::Menu);
    }
    assert_eq!(map.active_menus.len(), 1);
    let surviving_dialog_buttons = map
        .controls
        .iter()
        .filter(|c| c.layer == ControlLayer::Dialog && c.role == "button")
        .count();
    assert_eq!(
        surviving_dialog_buttons, 0,
        "dialog buttons should be trimmed before menu controls"
    );
}

#[test]
fn window_attached_open_menu_outranks_nested_dialog_popover() {
    let scope = ScopeKey::new("window-menu-vs-dialog-popover", 705, 45);
    let (mut snap, _) = build_finder_list_snapshots(&scope);
    for node in &mut snap.nodes {
        node.data.state_flags.retain(|f| f != "focused");
    }

    // Depth-1 Dialog containing a depth-2 Popover.
    let dialog_id = 7100;
    let dialog_idx = snap.nodes.len();
    snap.nodes.push(make_node(
        dialog_id,
        Some(1),
        dialog_idx,
        Some(0),
        "dialog",
        Some("Sheet Dialog"),
        Some("ax_role=AXSheet"),
        &[],
        &["ax", "enabled"],
        Some((100.0, 80.0, 400.0, 260.0)),
    ));
    let popover_id = 7200;
    let popover_idx = snap.nodes.len();
    snap.nodes.push(make_node(
        popover_id,
        Some(dialog_id),
        popover_idx,
        Some(dialog_idx),
        "popover",
        Some("Nested Popover"),
        Some("ax_role=AXPopover"),
        &[],
        &["ax", "enabled"],
        Some((280.0, 120.0, 200.0, 160.0)),
    ));
    for i in 0..5 {
        snap.nodes.push(make_node(
            7201 + i as u64,
            Some(popover_id),
            snap.nodes.len(),
            Some(popover_idx),
            "button",
            Some(&format!("Popover Item {i}")),
            Some("ax_role=AXButton"),
            &["click"],
            &["ax", "enabled"],
            Some((290.0, 140.0 + i as f64 * 26.0, 170.0, 22.0)),
        ));
    }

    // Depth-1 window-attached open context menu (layer_elevation 2 > Popover elevation 1).
    let menu_id = 7300;
    let menu_idx = snap.nodes.len();
    snap.nodes.push(make_node(
        menu_id,
        Some(1),
        menu_idx,
        Some(0),
        "menu",
        Some("Window Context Menu"),
        Some("ax_role=AXMenu"),
        &["cancel"],
        &["ax", "enabled"],
        Some((340.0, 180.0, 170.0, 100.0)),
    ));
    for (offset, label) in ["Copy Path", "Reveal", "Trash"].iter().enumerate() {
        snap.nodes.push(make_node(
            7301 + offset as u64,
            Some(menu_id),
            snap.nodes.len(),
            Some(menu_idx),
            "menu_item",
            Some(label),
            Some("ax_role=AXMenuItem"),
            &["click", "activate", "pick"],
            &["ax", "enabled"],
            Some((344.0, 186.0 + offset as f64 * 26.0, 160.0, 22.0)),
        ));
    }

    // Tight cap of 4 elements: only the 1 menu root + 3 menu items fit.
    let map = project_snapshot(
        &snap,
        &ProjectionRequest::default(),
        &CompactContextBudget {
            max_elements: 4,
            max_neighbors: 0,
            ..CompactContextBudget::default()
        },
    );
    assert_eq!(map.controls.len(), 4);
    assert!(map.controls.iter().all(|c| c.layer == ControlLayer::Menu));
    for label in ["Copy Path", "Reveal", "Trash"] {
        assert!(
            map.controls
                .iter()
                .any(|c| c.label.as_deref() == Some(label)),
            "window-attached menu item {label} must outrank nested Dialog->Popover"
        );
    }
}
