//! Exercise the real lane, observer, tree walker and retained action path.
use std::path::Path;
use std::time::{Duration, Instant};

use sky_cua_platform::diagnostics::DiagnosticBuilder;
use sky_cua_platform::model::{ActionName, ActionRequest};

use super::{Change, Projection};
use crate::ax::{AxRuntime, TreeBudget};
use crate::types::MacWindow;
use crate::windows;

async fn command(dir: &Path, name: &str) {
    let path = dir.join("command");
    std::fs::write(dir.join("next"), name).unwrap();
    std::fs::rename(dir.join("next"), &path).unwrap();
    let start = Instant::now();
    while path.exists() {
        assert!(start.elapsed() < Duration::from_secs(3));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn capture(ax: &AxRuntime, window: &MacWindow, name: &str) -> ActionRequest {
    let inventory = ax.windows().await;
    let rows: Vec<_> = inventory
        .rows
        .iter()
        .filter(|w| w.pid == window.pid)
        .cloned()
        .collect();
    let tree = ax
        .read_window_tree(window, &rows, TreeBudget::default(), Some(&inventory))
        .await
        .unwrap();
    let role = if name == "Notes" { "text" } else { "button" };
    let mut controls = tree
        .elements
        .into_iter()
        .filter(|e| e.role == role && e.name.as_deref() == Some(name));
    let control = controls
        .next()
        .unwrap_or_else(|| panic!("fixture control missing: {name}"));
    assert!(controls.next().is_none());
    ax.remember(name, window, &inventory, &mut DiagnosticBuilder::new())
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
#[ignore = "Sky Box Revisions fixture only"]
async fn live_ax_revisions() {
    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    let pid = std::env::var("REVISION_PID").unwrap().parse().unwrap();
    let dir = std::path::PathBuf::from(std::env::var("REVISION_DIR").unwrap());
    let window = windows::candidates()
        .into_iter()
        .find(|w| w.pid == pid && w.title.as_deref() == Some("Revision keypad"))
        .unwrap();
    let id = window.window_id;
    let ax = AxRuntime::new();
    let budget = TreeBudget::default();
    let read = |base, target| ax.changes(pid, id, base, target, budget);
    let seven = capture(&ax, &window, "7").await;
    let snapshot_index = seven.element_index;
    let mut view = Projection::default();
    let started = Instant::now();
    let first = read(None, None).await.unwrap();
    eprintln!(
        "full {:?} calls={} retained={} unsupported={:?}",
        started.elapsed(),
        first.round_trips,
        first.retained,
        first.unsupported
    );
    assert!(!first.partial && view.apply(&first));
    let original = view
        .nodes()
        .iter()
        .find(|row| row.data.role == "button" && row.data.name.as_deref() == Some("7"))
        .unwrap();
    let key = original.id;
    let old = original.data.element_index;
    let bounds = original.data.bounds.as_ref().unwrap();
    let point = (bounds.x + bounds.width / 2., bounds.y + bounds.height / 2.);
    ax.validate_action(&seven, Some(point), None, None)
        .await
        .unwrap();
    let output = view
        .nodes()
        .iter()
        .find(|row| row.data.name.as_deref() == Some("Result 0"))
        .unwrap()
        .id;
    command(&dir, "equals").await;
    let changed = read(view.revision(), None).await.unwrap();
    eprintln!(
        "reorder base={:?} partial={} dirty={:?} calls={} changes={} retained={}",
        changed.base,
        changed.partial,
        changed.dirty,
        changed.round_trips,
        changed.changes.len(),
        changed.retained
    );
    assert!(view.apply(&changed));
    // The old window-only check still accepts this point after the move.
    let observed = ax.observation(&seven).unwrap().unwrap();
    let reference = super::super::refs::AxRef::parse(
        seven
            .resolved_element
            .as_ref()
            .unwrap()
            .backend_ref
            .as_deref()
            .unwrap(),
    )
    .unwrap();
    let element = ax.inner.refs.lock().unwrap().get(&reference).unwrap();
    ax.inner
        .lanes
        .run(pid, Duration::from_secs(1), move |context, guard| {
            observed.validate(context, guard, Some(&element), Some(point))
        })
        .await
        .unwrap();
    let physical = ax.validate_action(&seven, Some(point), None, None).await;
    eprintln!(
        "old physical point error={:?}",
        physical.as_ref().err().map(|e| &e.code)
    );
    if view.lookup(changed.next, key).is_none() {
        eprintln!(
            "lost {:?}, post-reorder keys {:?}",
            key,
            view.nodes()
                .iter()
                .filter(|n| matches!(n.data.name.as_deref(), Some("7" | "%")))
                .map(|row| (row.id, row.data.element_index, row.data.name.as_deref()))
                .collect::<Vec<_>>()
        );
    }
    let moved = view.lookup(changed.next, key).unwrap().data.element_index;
    assert_ne!(old, moved);
    assert_eq!(physical.unwrap_err().code, "SnapshotStale");
    assert_eq!(view.nodes()[old].data.name.as_deref(), Some("%"));
    assert_eq!(view.nodes()[moved].data.name.as_deref(), Some("7"));
    eprintln!(
        "7 moved {old}->{moved}, old index now %, dirty={:?}",
        changed.dirty_to_readable
    );

    // Keep the original one-shot reference valid across more refreshes than
    // the per-process RefStore capacity. Do not select by the old position.
    let mut saved = 0;
    for _ in 0..8 {
        let start = Instant::now();
        let delta = read(view.revision(), Some(output)).await.unwrap();
        eprintln!(
            "warm {:?} calls={} reset={} retained={}",
            start.elapsed(),
            delta.round_trips,
            delta.base.is_none(),
            delta.retained
        );
        assert!(view.apply(&delta));
        if delta.refreshed.is_some() && delta.round_trips < first.round_trips {
            saved += 1;
        }
    }
    assert!(saved > 0);
    assert!(
        ax.try_semantic_action(&seven)
            .await
            .unwrap()
            .unwrap()
            .success
    );
    let effect = read(view.revision(), Some(output)).await.unwrap();
    assert!(view.apply(&effect));
    assert!(
        view.nodes()
            .iter()
            .any(|row| row.data.name.as_deref() == Some("Result seven"))
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("ledger")).unwrap(),
        "seven"
    );
    eprintln!(
        "effect dirty={:?} calls={}",
        effect.dirty_to_readable, effect.round_trips
    );
    assert!(effect.dirty_to_readable.is_some() || changed.dirty_to_readable.is_some());
    let fresh = read(view.revision(), None).await.unwrap();
    assert!(fresh.refreshed.is_none() && fresh.changes.is_empty());
    assert!(view.apply(&fresh));
    // A raw revision includes otherwise pruned ancestors. Only compare
    // snapshot indices with other snapshot indices for this negative control.
    assert_eq!(
        capture(&ax, &window, "%").await.element_index,
        snapshot_index
    );
    let details = capture(&ax, &window, "Details").await;
    let nested = view
        .nodes()
        .iter()
        .find(|row| row.data.role == "button" && row.data.name.as_deref() == Some("Details"))
        .unwrap();
    let nested_id = nested.id;
    assert_ne!(nested.parent, Some(view.nodes()[0].id));
    let folder = capture(&ax, &window, "Folder 0").await;
    command(&dir, "folders").await;
    let folders = read(view.revision(), None).await.unwrap();
    assert!(
        folders
            .changes
            .iter()
            .any(|op| matches!(op, Change::Remove(_)))
    );
    assert!(view.apply(&folders));
    assert!(
        view.nodes()
            .iter()
            .any(|r| r.data.name.as_deref() == Some("Folder 9"))
    );
    assert!(ax.try_semantic_action(&folder).await.is_err());
    assert!(view.lookup(folders.next, nested_id).is_none());
    assert!(
        view.nodes()
            .iter()
            .any(|row| row.data.name.as_deref() == Some("Details"))
    );
    assert!(ax.try_semantic_action(&details).await.is_err());
    let current_seven = capture(&ax, &window, "7").await;
    command(&dir, "reuse").await;
    assert!(ax.try_semantic_action(&current_seven).await.is_err());
    let partial = ax
        .changes(
            pid,
            id,
            view.revision(),
            None,
            TreeBudget {
                max_elements: 1,
                ..budget
            },
        )
        .await
        .unwrap();
    assert!(partial.partial && partial.base.is_none() && view.apply(&partial));
    let recovered = read(view.revision(), None).await.unwrap();
    assert!(!recovered.partial && recovered.base.is_none() && view.apply(&recovered));
    assert!(view.lookup(recovered.next, key).is_none());
    let missed = read(Some(first.next), None).await.unwrap();
    assert!(missed.base.is_none() && view.apply(&missed));
    assert_eq!(
        std::fs::read_to_string(dir.join("ledger")).unwrap(),
        "seven"
    );
    eprintln!(
        "ledger=seven. Folder, identical nested replacement and reused control refused. Reset and recovery verified"
    );
}

#[tokio::test]
#[ignore = "Sky Box Revisions fixture only"]
async fn live_ax_surfaces() {
    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    let pid = std::env::var("REVISION_PID").unwrap().parse().unwrap();
    let dir = std::path::PathBuf::from(std::env::var("REVISION_DIR").unwrap());
    let window = windows::candidates()
        .into_iter()
        .find(|w| w.pid == pid && w.title.as_deref() == Some("Revision keypad"))
        .unwrap();
    let id = window.window_id;
    let ax = AxRuntime::new();
    let budget = TreeBudget::default();
    let read = |base, target| ax.changes(pid, id, base, target, budget);
    let mut view = Projection::default();
    assert!(view.apply(&read(None, None).await.unwrap()));
    let key = view.nodes()[0].id;
    let ledger = || std::fs::read_to_string(dir.join("ledger")).unwrap_or_default();
    let before = ledger();
    let sibling = windows::candidates()
        .into_iter()
        .find(|w| w.pid == pid && w.title.as_deref() == Some("Revision sibling"))
        .unwrap();
    let other = ax
        .changes(pid, sibling.window_id, view.revision(), Some(key), budget)
        .await
        .unwrap();
    assert!(other.base.is_none() && view.apply(&other));
    assert!(view.lookup(other.next, key).is_none());
    let recycled = capture(&ax, &sibling, "Details").await;
    let bounds = recycled
        .resolved_element
        .as_ref()
        .unwrap()
        .bounds
        .as_ref()
        .unwrap();
    let center = (bounds.x + bounds.width / 2., bounds.y + bounds.height / 2.);
    command(&dir, "recycle-row").await;
    // No intervening revision pull or newer observation. Both routes must
    // refuse even though the retained button is still live at the same point.
    let semantic = ax.try_semantic_action(&recycled).await.unwrap_err();
    assert_eq!(semantic.code, "SnapshotStale");
    assert!(
        semantic.message.contains("recycled ancestor"),
        "{}",
        semantic.message
    );
    let physical = ax
        .validate_action(&recycled, Some(center), None, None)
        .await
        .unwrap_err();
    assert_eq!(physical.code, "SnapshotStale");
    assert!(
        physical.message.contains("recycled ancestor"),
        "{}",
        physical.message
    );
    assert_eq!(ledger(), before);
    eprintln!("Recycled same-handle Details refused on semantic and physical routes");
    let fresh = capture(&ax, &sibling, "Details").await;
    ax.validate_action(&fresh, Some(center), None, None)
        .await
        .unwrap();
    command(&dir, "unidentified").await;
    let anonymous = capture(&ax, &sibling, "Details").await;
    assert_eq!(
        ax.try_semantic_action(&anonymous).await.unwrap_err().code,
        "SnapshotStale"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("row-ledger")).unwrap(),
        "Folder B"
    );
    eprintln!("Fresh physical target verified. Unidentified row refused. Row ledger=Folder B");
    let mut editor = capture(&ax, &sibling, "Notes").await;
    editor.action = ActionName::SetValue;
    editor.arguments = serde_json::json!({"value": "Edited"});
    assert!(
        ax.try_semantic_action(&editor)
            .await
            .unwrap()
            .unwrap()
            .success
    );
    command(&dir, "check-editor").await;
    assert_eq!(
        std::fs::read_to_string(dir.join("notes")).unwrap(),
        "Edited"
    );
    let owner = read(view.revision(), None).await.unwrap();
    assert!(owner.base.is_none() && view.apply(&owner));
    command(&dir, "sheet").await;
    tokio::time::sleep(Duration::from_millis(650)).await;
    let sheet = capture(&ax, &window, "Apply").await;
    let attached = read(view.revision(), None).await.unwrap();
    assert!(attached.base.is_none() && view.apply(&attached));
    command(&dir, "replace").await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let replaced = read(view.revision(), None).await.unwrap();
    assert!(replaced.base.is_none());
    assert!(ax.try_semantic_action(&sheet).await.is_err());
    assert_eq!(ledger(), before);
    ax.reset().await;
    let end = Instant::now() + Duration::from_secs(3);
    while super::refresh::SLOTS.available_permits() != crate::ax::refs::READS_TOTAL {
        assert!(Instant::now() < end);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    eprintln!("Editor verified. Replaced sheet refused. Observer slots released");
}

#[tokio::test]
#[ignore = "Sky Box cold-engine fixture only"]
async fn live_engine_revisions() {
    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    let pid = std::env::var("ENGINE_PID").unwrap().parse().unwrap();
    let window = std::env::var("ENGINE_WINDOW").unwrap().parse().unwrap();
    let ax = AxRuntime::new();
    let mut view = Projection::default();
    for _ in 0..2 {
        let delta = ax
            .changes(pid, window, view.revision(), None, TreeBudget::default())
            .await
            .unwrap();
        assert!(delta.refreshed.is_none() && view.apply(&delta));
        assert_eq!(view.revision().is_none(), delta.partial);
        eprintln!(
            "engine calls={} partial={} reset={} retained={} unsupported={:?}",
            delta.round_trips,
            delta.partial,
            delta.base.is_none(),
            delta.retained,
            delta.unsupported
        );
    }
    ax.reset().await;
}
