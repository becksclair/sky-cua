use super::*;
use crate::{AxTree, WebGap, vocab};

// Synthetic trace for delta consumers. The token is a local CF object, never
// sent a message. The two "7" labels deliberately do not identify anything.
fn walk(rows: &[(i32, usize, &str)]) -> WalkOutput {
    let mut output = WalkOutput {
        tree: AxTree {
            elements: vec![],
            truncated: false,
            timed_out: false,
            web_gap: None,
        },
        handles: vec![],
        stamps: vec![],
        attrs: vec![],
        stats: Default::default(),
    };
    for (i, &(token, parent, title)) in rows.iter().enumerate() {
        let attrs = vocab::RawAttrs {
            role: Some(
                match title {
                    "window" => "AXWindow",
                    "row" => "AXRow",
                    _ => "AXButton",
                }
                .into(),
            ),
            title: Some(title.into()),
            ..Default::default()
        };
        output.handles.push(AxElement::application(token));
        let mut stamp = Stamp::from_attrs(&attrs);
        stamp.virtualized_parent = i > 0 && !output.stamps[parent].reusable();
        output.stamps.push(stamp);
        output
            .tree
            .elements
            .push(vocab::draft(&attrs, None).into_node(
                i,
                (i > 0).then_some(parent),
                "private".into(),
            ));
    }
    output
}

const FIRST: &[(i32, usize, &str)] = &[
    (1, 0, "window"),
    (2, 0, "7"),
    (3, 0, "%"),
    (4, 0, "7"),
    (5, 0, "old"),
];
const NEXT: &[(i32, usize, &str)] = &[
    (1, 0, "window"),
    (3, 0, "%"),
    (4, 0, "7"),
    (2, 2, "7"),
    (6, 0, "new"),
];

#[test]
fn diff_replays_reorder_reparent_insert_remove_and_duplicate_labels() {
    let (a, first) = Baseline::from_walk(walk(FIRST), None);
    let seven = a.view.nodes[1].id;
    let (b, next) = Baseline::from_walk(walk(NEXT), Some(&a));
    let (_, last) = Baseline::from_walk(walk(FIRST), Some(&b));
    let mut view = Projection::default();
    assert!(view.apply(&first));
    assert!(!view.apply(&last));
    assert_eq!(view.nodes(), a.view.nodes());
    assert!(view.apply(&next));
    assert!(!view.apply(&next));
    assert!(!view.apply(&first));
    assert_eq!(view.nodes(), b.view.nodes());
    assert!(view.nodes().iter().all(|n| n.data.backend_ref.is_none()));
    assert_eq!(view.lookup(next.next, seven).unwrap().data.element_index, 3);
    assert_eq!(view.nodes()[1].data.name.as_deref(), Some("%"));
    assert!(view.lookup(first.next, seven).is_none());
    assert!(
        next.changes
            .iter()
            .any(|c| matches!(c, Change::Reparent(n) if n.id == seven))
    );
    assert!(next.changes.iter().any(|c| matches!(c, Change::Remove(_))));
    assert!(next.changes.iter().any(|c| matches!(c, Change::Insert(_))));
    assert!(next.changes.iter().any(|c| matches!(c, Change::Update(_))));
    assert!(view.apply(&last));
}

#[test]
fn incomplete_or_ambiguous_walk_cannot_delete_or_supply_a_base() {
    let (a, first) = Baseline::from_walk(walk(FIRST), None);
    for kind in 0..4 {
        let mut output = walk(&FIRST[..2]);
        match kind {
            0 => output.tree.truncated = true,
            1 => output.tree.timed_out = true,
            2 => output.tree.web_gap = Some(WebGap::Content),
            _ => output.handles[1] = output.handles[0].clone(),
        }
        let (_, partial) = Baseline::from_walk(output, Some(&a));
        assert!(partial.partial);
        assert!(partial.base.is_none());
        assert_eq!(partial.retained, 0);
        assert!(matches!(partial.changes.as_slice(), [Change::Reset(_)]));
        let mut view = Projection::default();
        assert!(view.apply(&first));
        assert!(view.apply(&partial));
        assert_eq!(view.revision(), None);
        assert!(view.lookup(partial.next, view.nodes()[0].id).is_none());
        let (_, recovery) = Baseline::from_walk(walk(NEXT), None);
        assert!(view.apply(&recovery));
        assert!(view.lookup(recovery.next, a.view.nodes[1].id).is_none());
    }
}

#[test]
fn new_object_changed_role_or_virtualized_ancestor_breaks_identity() {
    let rows = &[
        (1, 0, "window"),
        (2, 0, "7"),
        (3, 0, "row"),
        (4, 2, "7"),
        (5, 0, "7"),
    ];
    let (a, _) = Baseline::from_walk(walk(rows), None);
    let mut replaced = walk(rows);
    replaced.handles[1] = AxElement::application(20);
    replaced.stamps[4] = Stamp::default();
    let (b, _) = Baseline::from_walk(replaced, Some(&a));
    for i in 1..rows.len() {
        assert_ne!(a.view.nodes[i].id, b.view.nodes[i].id);
    }
}

#[test]
fn hints_map_retained_objects_to_the_right_base_or_resync() {
    use crate::observer::Pending;
    let (a, _) = Baseline::from_walk(walk(FIRST), None);
    let mut pending = Pending::default();
    assert_eq!(pending.scope(Some(&a)), Dirty::Unknown);
    pending.targets.push(a.handles[1].clone());
    assert_eq!(
        pending.scope(Some(&a)),
        Dirty::Targets(vec![a.view.nodes[1].id])
    );
    let (b, _) = Baseline::from_walk(walk(NEXT), Some(&a));
    assert_eq!(
        pending.scope(Some(&b)),
        Dirty::Targets(vec![b.view.nodes[3].id])
    );
    pending.targets.push(AxElement::application(99));
    assert_eq!(pending.scope(Some(&b)), Dirty::Window);
    pending.lost = true;
    assert_eq!(pending.scope(Some(&b)), Dirty::Lost);
}

#[test]
fn reparenting_out_of_a_recycled_row_cannot_resurrect_a_child() {
    let (a, _) = Baseline::from_walk(walk(&[(1, 0, "window"), (2, 0, "row"), (3, 1, "7")]), None);
    let (b, _) = Baseline::from_walk(walk(&[(1, 0, "window"), (3, 0, "7")]), Some(&a));
    assert_ne!(a.view.nodes[2].id, b.view.nodes[1].id);
}

#[test]
fn repeated_subtree_retires_both_paths_without_losing_unrelated_controls() {
    let repeated = &[
        (1, 0, "window"),
        (2, 0, "7"),
        (3, 0, "shared"),
        (4, 2, "child"),
        (3, 0, "shared"),
        (4, 4, "child"),
    ];
    let (a, first) = Baseline::from_walk(walk(repeated), None);
    let (b, next) = Baseline::from_walk(walk(repeated), Some(&a));
    assert!(!first.partial && !next.partial);
    assert_eq!(a.view.nodes[1].id, b.view.nodes[1].id);
    for i in 2..repeated.len() {
        assert_ne!(a.view.nodes[i].id, b.view.nodes[i].id);
    }
}

#[test]
fn missed_toolbar_child_requires_resync_but_does_not_prevent_chromium_wake() {
    let mut output = walk(FIRST);
    output.stats.incomplete = true;
    output.stats.standard_window = true;
    assert!(crate::chromium::should_activate(&output));
    assert_eq!(crate::chromium::web_gap(&output), Some(WebGap::Content));
    let (_, delta) = Baseline::from_walk(output, None);
    assert!(delta.partial);
}

#[test]
fn destruction_cannot_reuse_a_token_or_its_nested_child_but_keeps_other_keys() {
    let (mut before, _) = Baseline::from_walk(walk(NEXT), None);
    let destroyed = before.handles[2].clone();
    let output = walk(NEXT);
    let base = before.surviving(&[destroyed]);
    let (after, delta) = Baseline::from_walk(output, base);
    assert_eq!(delta.base, before.view.revision());
    for i in [0, 1, 4] {
        assert_eq!(before.view.nodes[i].id, after.view.nodes[i].id);
    }
    for i in [2, 3] {
        assert_ne!(before.view.nodes[i].id, after.view.nodes[i].id);
    }
}

#[test]
fn appkit_button_below_unknown_wrapper_survives_reorder() {
    // AppKit 26 exposes AXUnknown "7" > AXButton "7", both at the same bounds.
    fn keypad(keys: [(i32, &str); 2]) -> WalkOutput {
        let [(a, first), (b, next)] = keys;
        let mut output = walk(&[
            (1, 0, "window"),
            (a, 0, first),
            (a + 1, 1, first),
            (b, 0, next),
            (b + 1, 3, next),
        ]);
        for i in [1, 3] {
            output.stamps[i] = Stamp::from_attrs(&vocab::RawAttrs {
                role: Some("AXUnknown".into()),
                title: output.tree.elements[i].name.clone(),
                ..Default::default()
            });
        }
        output
    }
    let (a, _) = Baseline::from_walk(keypad([(2, "7"), (4, "%")]), None);
    let (b, _) = Baseline::from_walk(keypad([(4, "%"), (2, "7")]), Some(&a));
    let key = b
        .view
        .lookup(b.view.revision().unwrap(), a.view.nodes[2].id)
        .unwrap();
    assert_eq!(key.data.element_index, 4);
    assert_eq!(key.data.name.as_deref(), Some("7"));
    assert_eq!(b.view.nodes[2].data.name.as_deref(), Some("%"));
}

#[test]
fn incremental_refresh_keeps_protruding_ax_menu_and_items_onscreen() {
    let attrs_for = |i: usize| -> vocab::RawAttrs {
        match i {
            0 => vocab::RawAttrs {
                role: Some("AXWindow".into()),
                title: Some("Host Window".into()),
                position: Some((10.0, 10.0)),
                size: Some((200.0, 120.0)),
                enabled: Some(true),
                ..Default::default()
            },
            1 => vocab::RawAttrs {
                role: Some("AXButton".into()),
                title: Some("Clipped Button".into()),
                position: Some((260.0, 20.0)),
                size: Some((60.0, 24.0)),
                enabled: Some(true),
                actions: vec!["AXPress".into()],
                ..Default::default()
            },
            2 => vocab::RawAttrs {
                role: Some("AXMenu".into()),
                position: Some((240.0, 40.0)),
                size: Some((140.0, 90.0)),
                enabled: Some(true),
                actions: vec!["AXCancel".into()],
                ..Default::default()
            },
            3 => vocab::RawAttrs {
                role: Some("AXMenuItem".into()),
                title: Some("Menu Copy".into()),
                position: Some((244.0, 46.0)),
                size: Some((132.0, 22.0)),
                enabled: Some(true),
                actions: vec!["AXPress".into()],
                ..Default::default()
            },
            _ => unreachable!(),
        }
    };

    let parents = [None, Some(0), Some(0), Some(2)];
    let handles: Vec<AxElement> = (1..=4).map(AxElement::application).collect();
    let window_frame = vocab::desktop_frame(&attrs_for(0));
    let menu_frame = vocab::desktop_frame(&attrs_for(2));
    let frames = [window_frame, window_frame, menu_frame, menu_frame];

    let mut initial = WalkOutput {
        tree: AxTree {
            elements: Vec::new(),
            truncated: false,
            timed_out: false,
            web_gap: None,
        },
        handles: handles.clone(),
        stamps: Vec::new(),
        attrs: Vec::new(),
        stats: Default::default(),
    };
    for i in 0..4 {
        let attrs = attrs_for(i);
        initial.stamps.push(Stamp::from_attrs(&attrs));
        initial
            .tree
            .elements
            .push(vocab::draft(&attrs, frames[i]).into_node(i, parents[i], String::new()));
    }

    let (baseline, _) = Baseline::from_walk(initial, None);
    let clipped_btn_id = baseline.view.nodes[1].id;
    let menu_id = baseline.view.nodes[2].id;
    let menu_item_id = baseline.view.nodes[3].id;

    let children_for = |i: usize| -> Vec<AxElement> {
        match i {
            0 => vec![handles[1].clone(), handles[2].clone()],
            2 => vec![handles[3].clone()],
            _ => Vec::new(),
        }
    };

    // Refreshing the protruding AXMenuItem refreshes AXWindow -> AXMenu -> AXMenuItem.
    // Both AXMenu and AXMenuItem must stay onscreen even though both lie entirely
    // outside the root AXWindow frame.
    let mut stats = crate::tree::WalkStats::default();
    let (walk_out, refreshed) = baseline
        .refresh_with_reader(
            &Dirty::Targets(vec![menu_item_id]),
            None,
            &mut stats,
            |handle, _| {
                let idx = handles.iter().position(|h| h == handle)?;
                Some((attrs_for(idx), children_for(idx), false))
            },
        )
        .expect("targeted refresh of protruding menu item should succeed");
    assert!(refreshed.contains(&menu_id));
    assert!(refreshed.contains(&menu_item_id));
    assert!(
        !walk_out.tree.elements[2]
            .state_flags
            .iter()
            .any(|f| f == "offscreen"),
        "protruding AXMenu must not be marked offscreen on incremental refresh"
    );
    assert!(
        !walk_out.tree.elements[3]
            .state_flags
            .iter()
            .any(|f| f == "offscreen"),
        "AXMenuItem inside protruding AXMenu must not be marked offscreen on incremental refresh"
    );

    // Non-menu controls outside the root AXWindow still clip against AXWindow.
    let mut stats = crate::tree::WalkStats::default();
    let (btn_out, _) = baseline
        .refresh_with_reader(
            &Dirty::Targets(vec![clipped_btn_id]),
            None,
            &mut stats,
            |handle, _| {
                let idx = handles.iter().position(|h| h == handle)?;
                Some((attrs_for(idx), children_for(idx), false))
            },
        )
        .expect("targeted refresh of outside button should succeed");
    assert!(
        btn_out.tree.elements[1]
            .state_flags
            .iter()
            .any(|f| f == "offscreen"),
        "non-menu button outside AXWindow must still be marked offscreen"
    );
}
