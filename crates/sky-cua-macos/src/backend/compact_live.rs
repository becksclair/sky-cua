//! Live macOS Accessibility proof against the isolated Sky Box
//! `CompactContext` AppKit fixture. Exercises `#166` real AX revisions,
//! compact maps, incremental deltas, reconstruction equality, parameterized
//! detail reads (`AXStringForRange`, `AXLineForIndex`, `AXRangeForLine`,
//! `AXBoundsForRange`), protected-field redaction, foreign-session/stale-ID
//! refusal, and non-eviction of one-shot action handles/observations.

use std::path::Path;
use std::time::{Duration, Instant};

use sky_cua_platform::diagnostics::DiagnosticBuilder;
use sky_cua_platform::model::{ActionName, ActionRequest};

use crate::ax::TreeBudget;
use crate::ax::compact::CompactAccessibilitySession;
use crate::backend::MacosDesktopBackend;
use crate::compact_context::{
    CompactContextBudget, CompactContextClient, Completeness, ControlDetailPayload,
    ControlDetailQuery, ControlQuery, DetailAttribute, ImageFallbackReason, PROTECTED_SENTINEL,
    ProjectionRequest, ResolveError, ScopeKey, ScopedControlId, TargetDecision, decide_target,
};
use crate::types::MacWindow;
use crate::windows;

async fn send_command(dir: &Path, name: &str) {
    let path = dir.join("command");
    std::fs::write(dir.join("next"), name).unwrap();
    std::fs::rename(dir.join("next"), &path).unwrap();
    let start = Instant::now();
    while path.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "fixture did not consume command {name}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn capture_one_shot_button(
    backend: &MacosDesktopBackend,
    window: &MacWindow,
    name: &str,
) -> ActionRequest {
    let inventory = backend.ax.windows().await;
    let rows: Vec<_> = inventory
        .rows
        .iter()
        .filter(|w| w.pid == window.pid)
        .cloned()
        .collect();
    let tree = backend
        .ax
        .read_window_tree(window, &rows, TreeBudget::default(), Some(&inventory))
        .await
        .unwrap();
    let mut controls = tree
        .elements
        .into_iter()
        .filter(|e| e.role == "button" && e.name.as_deref() == Some(name));
    let control = controls
        .next()
        .unwrap_or_else(|| panic!("fixture button missing: {name}"));
    assert!(controls.next().is_none(), "expected unique button {name}");
    backend
        .ax
        .remember(name, window, &inventory, &mut DiagnosticBuilder::new())
        .await;
    ActionRequest {
        action: ActionName::ActivateElement,
        snapshot_id: Some(name.into()),
        appshot_id: None,
        element_index: Some(control.element_index),
        arguments: Default::default(),
        resolved_element: Some(control),
        resolved_target_element: None,
        resolved_capture: None,
        resolved_focused_app: Some(windows::window_to_focused_app(window, &[])),
        environment: None,
    }
}

#[tokio::test]
#[ignore = "Sky Box CompactContext fixture only"]
async fn live_compact_context_and_detail() {
    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    let pid: i32 = std::env::var("COMPACT_PID").unwrap().parse().unwrap();
    let dir = std::path::PathBuf::from(std::env::var("COMPACT_DIR").unwrap());
    let main_window = windows::candidates()
        .into_iter()
        .find(|w| w.pid == pid && w.title.as_deref() == Some("Compact Context Fixture"))
        .expect("Compact Context Fixture window not found");
    let sibling_window = windows::candidates()
        .into_iter()
        .find(|w| w.pid == pid && w.title.as_deref() == Some("Compact Context Sibling"))
        .expect("Compact Context Sibling window not found");

    let backend = MacosDesktopBackend::new();

    // 1. Capture a real one-shot action handle BEFORE running compact context
    // pulls so we prove read-only compact projections & detail reads NEVER
    // evict RefStore handles or observations.
    let one_shot_seven = capture_one_shot_button(&backend, &main_window, "7").await;

    // 2. Bounded compact projection (max_elements=28 against 90+ controls).
    let budget = CompactContextBudget {
        max_elements: 28,
        ..CompactContextBudget::default()
    };
    let mut session = CompactAccessibilitySession::new(budget);
    let req = ProjectionRequest::default();

    let pull1 = backend
        .accessibility_compact_changes(&mut session, pid, main_window.window_id, &req)
        .await
        .unwrap();
    let scope = pull1.update.scope().clone();
    let rev1 = pull1.update.revision();
    let pull1_json = serde_json::to_string(&pull1.update).unwrap();
    assert!(pull1.update.is_reset());
    assert!(pull1_json.len() <= budget.max_response_bytes);
    assert!(
        !pull1_json.contains(PROTECTED_SENTINEL),
        "protected sentinel leaked in initial compact map!"
    );

    let mut client = CompactContextClient::new(scope.clone());
    client.apply(&pull1.update).unwrap();
    let map1 = client.current().unwrap().clone();
    assert_eq!(map1.completeness, Completeness::Bounded);
    assert!(map1.omissions.omitted_elements > 0);
    assert!(map1.omissions.protected_redacted >= 1);

    eprintln!(
        "compact pull1 rev={} bytes={} controls={} omitted={} pruned={} ax_trips={}",
        rev1,
        pull1_json.len(),
        map1.controls.len(),
        map1.omissions.omitted_elements,
        map1.omissions.pruned_wrappers,
        pull1.ax_round_trips
    );

    // 3. Verify equal-label disambiguation ("Delete" in "Billing" vs "Shipping").
    let billing_del = decide_target(
        &map1,
        &ControlQuery::by_label("button", "Delete").with_ancestry("Billing"),
        &scope,
        Some(rev1),
    );
    let shipping_del = decide_target(
        &map1,
        &ControlQuery::by_label("button", "Delete").with_ancestry("Shipping"),
        &scope,
        Some(rev1),
    );
    let ambig_del = decide_target(
        &map1,
        &ControlQuery::by_label("button", "Delete"),
        &scope,
        Some(rev1),
    );
    match (&billing_del, &shipping_del) {
        (
            TargetDecision::UseControl { id: b_id, .. },
            TargetDecision::UseControl { id: s_id, .. },
        ) => assert_ne!(b_id, s_id),
        other => panic!("expected disambiguated Billing/Shipping Delete, got {other:?}"),
    }
    assert!(matches!(
        ambig_del,
        TargetDecision::StopForDisambiguation { .. }
    ));

    // 4. Targeted detail read on the protected NSSecureTextField MUST redact!
    // AppKit may expose an outer wrapper carrying the accessibility label
    // alongside the inner protected AXTextField (subrole=AXSecureTextField), so
    // match the actual protected text control explicitly.
    let vault_ctrl = map1
        .controls
        .iter()
        .find(|c| c.role == "text" && c.state.protected)
        .unwrap_or_else(|| {
            panic!(
                "protected Vault Password text field missing; controls={:?}",
                map1.controls
                    .iter()
                    .map(|c| (
                        &c.role,
                        &c.label,
                        c.state.protected,
                        &c.disambiguation.subrole
                    ))
                    .collect::<Vec<_>>()
            )
        });
    assert!(vault_ctrl.state.protected);
    assert!(vault_ctrl.value.is_none());
    assert!(
        vault_ctrl
            .text
            .as_ref()
            .is_none_or(|t| t.content_suppressed && t.preview.is_none())
    );
    let prot_detail = backend
        .accessibility_control_detail(
            &scope,
            rev1,
            &vault_ctrl.id,
            &ControlDetailQuery::TextRange {
                start_utf16: 0,
                length_utf16: 64,
            },
            &budget,
        )
        .await
        .unwrap();
    assert!(prot_detail.protected && prot_detail.content_suppressed);
    assert!(matches!(
        prot_detail.payload,
        ControlDetailPayload::Redacted { .. }
    ));
    assert!(
        !serde_json::to_string(&prot_detail)
            .unwrap()
            .contains(PROTECTED_SENTINEL)
    );

    // 4b. Targeted attribute read requesting Value & ValueDescription on the
    // protected NSSecureTextField MUST redact both and set content_suppressed (S8).
    let prot_attrs = backend
        .accessibility_control_detail(
            &scope,
            rev1,
            &vault_ctrl.id,
            &ControlDetailQuery::Attributes {
                attributes: vec![
                    DetailAttribute::Title,
                    DetailAttribute::Value,
                    DetailAttribute::ValueDescription,
                    DetailAttribute::SelectedTextRange,
                ],
            },
            &budget,
        )
        .await
        .unwrap();
    assert!(prot_attrs.protected && prot_attrs.content_suppressed);
    let prot_attrs_json = serde_json::to_string(&prot_attrs).unwrap();
    assert!(!prot_attrs_json.contains(PROTECTED_SENTINEL));
    assert!(prot_attrs_json.len() <= budget.detail_max_bytes);
    if let ControlDetailPayload::Attributes { ref values, .. } = prot_attrs.payload {
        assert!(!values.contains_key("value"));
        assert!(!values.contains_key("value_description"));
        assert!(!values.contains_key("selected_text_range"));
    } else {
        panic!("expected Attributes payload, got {:?}", prot_attrs.payload);
    }

    // 5. Targeted parameterized detail reads on unprotected NSTextView ("Document Notes").
    let notes_ctrl = map1
        .controls
        .iter()
        .find(|c| c.label.as_deref() == Some("Document Notes"))
        .expect("Document Notes editor missing");
    assert!(!notes_ctrl.state.protected);

    let range_detail = backend
        .accessibility_control_detail(
            &scope,
            rev1,
            &notes_ctrl.id,
            &ControlDetailQuery::TextRange {
                start_utf16: 0,
                length_utf16: 15,
            },
            &budget,
        )
        .await
        .unwrap();
    assert!(!range_detail.protected && !range_detail.content_suppressed);
    match &range_detail.payload {
        ControlDetailPayload::TextRange {
            text: Some(text),
            used_parameterized_read,
            ..
        } => {
            assert_eq!(text, "Line zero alpha");
            assert!(*used_parameterized_read);
        }
        other => panic!("expected TextRange payload, got {other:?}"),
    }

    let line_detail = backend
        .accessibility_control_detail(
            &scope,
            rev1,
            &notes_ctrl.id,
            &ControlDetailQuery::TextLine { index_utf16: 20 },
            &budget,
        )
        .await
        .unwrap();
    match &line_detail.payload {
        ControlDetailPayload::TextLine {
            line_number: Some(line),
            text: Some(text),
            used_parameterized_read: true,
            ..
        } => {
            assert_eq!(*line, 1);
            assert!(
                text.contains("Line one beta"),
                "unexpected line text: {text}"
            );
        }
        other => panic!("expected TextLine payload, got {other:?}"),
    }

    let bounds_detail = backend
        .accessibility_control_detail(
            &scope,
            rev1,
            &notes_ctrl.id,
            &ControlDetailQuery::RangeBounds {
                start_utf16: 0,
                length_utf16: 4,
            },
            &budget,
        )
        .await
        .unwrap();
    match &bounds_detail.payload {
        ControlDetailPayload::RangeBounds {
            bounds: Some(bounds),
            used_parameterized_read: true,
            ..
        } => {
            assert!(bounds.w > 0.0 && bounds.h > 0.0);
        }
        other => panic!("expected RangeBounds payload, got {other:?}"),
    }

    let attr_detail = backend
        .accessibility_control_detail(
            &scope,
            rev1,
            &notes_ctrl.id,
            &ControlDetailQuery::Attributes {
                attributes: vec![
                    DetailAttribute::NumberOfCharacters,
                    DetailAttribute::VisibleCharacterRange,
                    DetailAttribute::Bounds,
                ],
            },
            &budget,
        )
        .await
        .unwrap();
    assert!(matches!(
        attr_detail.payload,
        ControlDetailPayload::Attributes { ref values, .. } if values.contains_key("number_of_characters")
    ));
    eprintln!(
        "live parameterized reads ok: range_trips={} line_trips={} bounds_trips={} attr_trips={}",
        range_detail.ax_round_trips,
        line_detail.ax_round_trips,
        bounds_detail.ax_round_trips,
        attr_detail.ax_round_trips
    );

    // 6. Mid-getter protection flip: app flips `isAccessibilityProtectedContent`
    // to true INSIDE `accessibilityString(for:)` and returns the sentinel.
    // Our post-getter live protection check MUST discard it and return Redacted!
    send_command(&dir, "protect-on-read").await;
    let mid_getter_detail = backend
        .accessibility_control_detail(
            &scope,
            rev1,
            &notes_ctrl.id,
            &ControlDetailQuery::TextRange {
                start_utf16: 0,
                length_utf16: 64,
            },
            &budget,
        )
        .await
        .unwrap();
    assert!(mid_getter_detail.protected && mid_getter_detail.content_suppressed);
    assert!(matches!(
        mid_getter_detail.payload,
        ControlDetailPayload::Redacted { ref reason } if reason == "protection_changed_during_read"
    ));
    assert!(
        !serde_json::to_string(&mid_getter_detail)
            .unwrap()
            .contains(PROTECTED_SENTINEL),
        "protected sentinel leaked during mid-getter protection flip!"
    );

    // 6a. Pre-read protection flip: once protected, a subsequent TextRange read
    // redacts before invoking the getter at all.
    send_command(&dir, "protect-notes").await;
    let flipped_detail = backend
        .accessibility_control_detail(
            &scope,
            rev1,
            &notes_ctrl.id,
            &ControlDetailQuery::TextRange {
                start_utf16: 0,
                length_utf16: 64,
            },
            &budget,
        )
        .await
        .unwrap();
    assert!(flipped_detail.protected && flipped_detail.content_suppressed);
    assert!(matches!(
        flipped_detail.payload,
        ControlDetailPayload::Redacted { .. }
    ));
    assert!(
        !serde_json::to_string(&flipped_detail)
            .unwrap()
            .contains(PROTECTED_SENTINEL),
        "protected sentinel leaked after live protection flip!"
    );

    // 6b. Virtualized row detail read (S2): FIRST prove a positive read-only
    // detail read on the unchanged identified row ("Folder A" -> "Details"),
    // THEN recycle "Folder A" -> "Folder B" and prove the exact same detail
    // read fails closed with SnapshotStale.
    let row_details = map1
        .controls
        .iter()
        .find(|c| c.label.as_deref() == Some("Details") && c.disambiguation.virtualized)
        .expect("virtualized row 'Details' control missing from map1");
    let pre_recycle = backend
        .accessibility_control_detail(
            &scope,
            rev1,
            &row_details.id,
            &ControlDetailQuery::Attributes {
                attributes: vec![DetailAttribute::Title],
            },
            &budget,
        )
        .await
        .expect("unchanged identified virtualized row detail read must succeed");
    assert!(matches!(
        pre_recycle.payload,
        ControlDetailPayload::Attributes { ref values, .. }
            if values.get("title").and_then(|v| v.as_str()) == Some("Details")
    ));
    eprintln!(
        "pre-recycle row detail read ok: ax_trips={}",
        pre_recycle.ax_round_trips
    );

    send_command(&dir, "recycle-row").await;
    let stale_row = backend
        .accessibility_control_detail(
            &scope,
            rev1,
            &row_details.id,
            &ControlDetailQuery::Attributes {
                attributes: vec![DetailAttribute::Title],
            },
            &budget,
        )
        .await
        .unwrap_err();
    assert_eq!(stale_row.code, "SnapshotStale");
    eprintln!(
        "recycled row detail read failed closed: {}",
        stale_row.message
    );

    // 6c. Foreign session & stale revision detail queries MUST fail closed!
    let foreign_scope = ScopeKey::new("foreign-session", pid, main_window.window_id);
    assert!(
        backend
            .accessibility_control_detail(
                &foreign_scope,
                rev1,
                &ScopedControlId::new(&foreign_scope, notes_ctrl.id.node_id().unwrap()),
                &ControlDetailQuery::TextRange {
                    start_utf16: 0,
                    length_utf16: 5,
                },
                &budget,
            )
            .await
            .is_err()
    );
    assert!(
        backend
            .accessibility_control_detail(
                &scope,
                rev1 + 999,
                &notes_ctrl.id,
                &ControlDetailQuery::TextRange {
                    start_utf16: 0,
                    length_utf16: 5,
                },
                &budget,
            )
            .await
            .is_err()
    );

    // 7. Reorder "7" and "%" in live AppKit and pull incremental update.
    let seven_before = decide_target(
        &map1,
        &ControlQuery::by_label("button", "7").with_action("click"),
        &scope,
        Some(rev1),
    );
    let TargetDecision::UseControl {
        id: seven_id,
        display_index: seven_idx_before,
        ..
    } = seven_before
    else {
        panic!("expected unique '7' button before swap, got {seven_before:?}");
    };

    send_command(&dir, "swap").await;
    let pull2 = backend
        .accessibility_compact_changes(&mut session, pid, main_window.window_id, &req)
        .await
        .unwrap();
    let rev2 = pull2.update.revision();
    let pull2_json = serde_json::to_string(&pull2.update).unwrap();
    assert!(!pull2_json.contains(PROTECTED_SENTINEL));
    client.apply(&pull2.update).unwrap();
    let map2 = client.current().unwrap();

    // Old rev1 lookup fails StaleRevision; new rev2 preserves seven_id at new index.
    assert!(matches!(
        client.resolve(&scope, rev1, &seven_id),
        Err(ResolveError::StaleRevision { .. })
    ));
    let seven_after = client.resolve(&scope, rev2, &seven_id).unwrap();
    assert_ne!(seven_after.display_index, seven_idx_before);
    assert_eq!(seven_after.label.as_deref(), Some("7"));

    // Verify independent full-reset reconstruction equivalence!
    let mut fresh_session = CompactAccessibilitySession::new(budget);
    let fresh_pull = backend
        .accessibility_compact_changes(&mut fresh_session, pid, main_window.window_id, &req)
        .await
        .unwrap();
    let fresh_map = match &fresh_pull.update {
        crate::compact_context::CompactContextUpdate::Reset(m) => m,
        _ => panic!("fresh session must emit Reset"),
    };
    assert_eq!(map2.controls.len(), fresh_map.controls.len());
    assert_eq!(
        map2.omissions.omitted_elements,
        fresh_map.omissions.omitted_elements
    );
    assert_eq!(
        map2.controls
            .iter()
            .map(|c| (&c.role, &c.label, c.display_index))
            .collect::<Vec<_>>(),
        fresh_map
            .controls
            .iter()
            .map(|c| (&c.role, &c.label, c.display_index))
            .collect::<Vec<_>>()
    );
    eprintln!(
        "swap rev2={} is_reset={} delta_bytes={} fresh_bytes={} seven_idx={}->{}",
        rev2,
        pull2.update.is_reset(),
        pull2_json.len(),
        serde_json::to_string(fresh_map).unwrap().len(),
        seven_idx_before,
        seven_after.display_index
    );

    // 8. Run 6 more read-only compact pulls (> READS_PER_PROCESS=3) and prove:
    //    (a) zero ledger callbacks were fired by read-only projections
    //    (b) the earlier one-shot action handle for "7" was NOT evicted and
    //        still executes cleanly when authorized!
    for _ in 0..6 {
        let p = backend
            .accessibility_compact_changes(&mut session, pid, main_window.window_id, &req)
            .await
            .unwrap();
        client.apply(&p.update).unwrap();
    }
    let ledger_before = std::fs::read_to_string(dir.join("ledger")).unwrap_or_default();
    assert!(
        ledger_before.is_empty(),
        "read-only compact projections caused unexpected callbacks: {ledger_before}"
    );
    assert!(
        backend
            .ax
            .try_semantic_action(&one_shot_seven)
            .await
            .unwrap()
            .unwrap()
            .success
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("ledger")).unwrap(),
        "seven"
    );

    // 9. AX-poor sibling canvas window triggers scoped image fallback and
    // rejects cross-window control resolution.
    let mut sibling_session = CompactAccessibilitySession::new(budget);
    let sib_pull = backend
        .accessibility_compact_changes(&mut sibling_session, pid, sibling_window.window_id, &req)
        .await
        .unwrap();
    let sib_scope = sib_pull.update.scope().clone();
    assert_ne!(sib_scope.window_id, scope.window_id);
    // Foreign sibling update must be rejected by main window's client.
    assert!(client.apply(&sib_pull.update).is_err());

    let mut sib_client = CompactContextClient::new(sib_scope.clone());
    sib_client.apply(&sib_pull.update).unwrap();
    let sib_map = sib_client.current().unwrap();
    let canvas_decision = decide_target(
        sib_map,
        &ControlQuery::by_label("button", "Draw Circle"),
        &sib_scope,
        Some(sib_map.revision),
    );
    assert!(matches!(
        canvas_decision,
        TargetDecision::RequestScopedImage {
            reason: ImageFallbackReason::AxPoorCanvas | ImageFallbackReason::SparseSurface,
            ..
        }
    ));

    backend.ax.reset().await;
    eprintln!("live_compact_context_and_detail passed all checks!");
}

#[tokio::test]
#[ignore = "Sky Box CompactContext fixture only"]
async fn live_compact_context_open_menus() {
    use sky_cua_platform::backend::DesktopBackend;
    use sky_cua_platform::model::{
        CompactContextUpdate, ControlLayer, MacCompactMapOptions, MacWindowTarget,
    };

    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    let pid: i32 = std::env::var("COMPACT_PID").unwrap().parse().unwrap();
    let dir = std::path::PathBuf::from(std::env::var("COMPACT_DIR").unwrap());
    let main_window = windows::candidates()
        .into_iter()
        .find(|w| w.pid == pid && w.title.as_deref() == Some("Compact Context Fixture"))
        .expect("Compact Context Fixture window not found");

    let backend = MacosDesktopBackend::new();
    let target = MacWindowTarget {
        window_id: main_window.window_id.to_string(),
        pid: u32::try_from(pid).unwrap(),
    };
    let tight_options = MacCompactMapOptions {
        max_elements: Some(28),
        ..Default::default()
    };

    // 1. Baseline (all menus closed, app.mainMenu present): no active menu layer,
    // no menu bar leakage, every projected control belongs to ControlLayer::Window.
    let (resolved, update_closed, _) = backend
        .mac_compact_map("live-menus", Some(&target), false, &tight_options)
        .await
        .expect("closed baseline mac_compact_map must succeed");
    assert_eq!(resolved, target);
    let CompactContextUpdate::Reset(closed_map) = update_closed else {
        panic!("first mac_compact_map without base_revision must return Reset");
    };
    assert!(!closed_map.surface_signals.has_active_menu);
    assert!(closed_map.active_menus.is_empty());
    assert!(
        closed_map
            .controls
            .iter()
            .all(|c| c.layer == ControlLayer::Window && c.label.as_deref() != Some("Bar Open")),
        "closed menus and permanent menu bar must not leak into active menu layer"
    );

    // 2. Open NSPopUpButton menu at the tail of the crowded 80-item window:
    // all 3 popup menu items must survive max_elements=28 and carry ControlLayer::Menu.
    send_command(&dir, "open-popup").await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    let (_, update_popup, _) = backend
        .mac_compact_map("live-menus", Some(&target), false, &tight_options)
        .await
        .expect("open-popup mac_compact_map must succeed");
    let CompactContextUpdate::Reset(popup_map) = update_popup else {
        panic!("expected Reset without base_revision");
    };
    assert!(popup_map.surface_signals.has_active_menu);
    assert_eq!(popup_map.active_menus.len(), 1);
    for label in ["Alpha Option", "Beta Option", "Gamma Option"] {
        let item = popup_map
            .controls
            .iter()
            .find(|c| c.role == "menu_item" && c.label.as_deref() == Some(label))
            .unwrap_or_else(|| {
                panic!("open popup menu item {label} dropped under max_elements=28")
            });
        assert_eq!(item.layer, ControlLayer::Menu);
        assert!(!item.state.offscreen);
    }
    eprintln!(
        "live open-popup compact map ok: controls={} omitted={} active_menus={}",
        popup_map.controls.len(),
        popup_map.omissions.omitted_elements,
        popup_map.active_menus.len()
    );
    send_command(&dir, "close-overlays").await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    // 3. Open context menu (NSMenu.popUp) in the crowded window, queried via
    // frontmost=true over DesktopBackend::mac_compact_map: all 3 context menu
    // items (including "Delete") survive max_elements=28 with ControlLayer::Menu,
    // while background window controls remain ControlLayer::Window.
    send_command(&dir, "open-context-menu").await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    let (front_target, update_ctx, _) = backend
        .mac_compact_map("live-menus", None, true, &tight_options)
        .await
        .expect("open-context-menu frontmost mac_compact_map must succeed");
    assert_eq!(front_target, target);
    let CompactContextUpdate::Reset(ctx_map) = update_ctx else {
        panic!("expected Reset without base_revision");
    };
    assert!(ctx_map.surface_signals.has_active_menu);
    assert_eq!(ctx_map.active_menus.len(), 1);
    for label in ["Menu Copy", "Menu Duplicate", "Delete"] {
        let item = ctx_map
            .controls
            .iter()
            .find(|c| c.role == "menu_item" && c.label.as_deref() == Some(label))
            .unwrap_or_else(|| {
                panic!("open context menu item {label} dropped under max_elements=28")
            });
        assert_eq!(item.layer, ControlLayer::Menu);
        assert!(!item.state.offscreen);
        assert_eq!(item.state.enabled, Some(true));
    }
    assert!(
        ctx_map
            .controls
            .iter()
            .any(|c| c.layer == ControlLayer::Window),
        "window controls behind the open menu must be marked ControlLayer::Window"
    );
    eprintln!(
        "live open-context-menu compact map ok: controls={} omitted={} active_menus={}",
        ctx_map.controls.len(),
        ctx_map.omissions.omitted_elements,
        ctx_map.active_menus.len()
    );
    send_command(&dir, "close-overlays").await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    // 4. Open NSPopover in the crowded window: Popover Apply survives max_elements=28
    // and carries ControlLayer::Popover.
    send_command(&dir, "open-popover").await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    let (_, update_pop, _) = backend
        .mac_compact_map("live-menus", Some(&target), false, &tight_options)
        .await
        .expect("open-popover mac_compact_map must succeed");
    let CompactContextUpdate::Reset(pop_map) = update_pop else {
        panic!("expected Reset without base_revision");
    };
    assert!(pop_map.surface_signals.has_active_dialog);
    assert!(!pop_map.surface_signals.has_active_menu);
    let pop_apply = pop_map
        .controls
        .iter()
        .find(|c| c.label.as_deref() == Some("Popover Apply"))
        .expect("Popover Apply button dropped under max_elements=28");
    assert_eq!(pop_apply.layer, ControlLayer::Popover);
    eprintln!(
        "live open-popover compact map ok: controls={} omitted={} active_dialogs={}",
        pop_map.controls.len(),
        pop_map.omissions.omitted_elements,
        pop_map.active_dialogs.len()
    );
    send_command(&dir, "close-overlays").await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    backend.ax.reset().await;
    eprintln!("live_compact_context_open_menus passed all checks!");
}
