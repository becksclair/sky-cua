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
