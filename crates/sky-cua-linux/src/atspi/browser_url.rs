//! Verified active browser URL extraction for Linux AT-SPI windows.
//!
//! Only extracts a URL when:
//! 1. The target window belongs to a known desktop browser.
//! 2. Exact AT-SPI window correlation (`match_window_accessibility`) succeeded.
//! 3. Primary source (unforgeable by page content): AT-SPI `org.a11y.atspi.Document`
//!    interface on an active top-level `DocumentWeb` / `DocumentFrame` inside the
//!    matched window (`GetAttributeValue("DocURL")` or `GetAttributes()` keys
//!    `"DocURL"`, `"URI"`, `"url"`).
//! 4. Secondary fallback (only when no `Document` attribute is available): an
//!    address-bar `Entry`/`Text` inside a browser chrome `ToolBar` — never inside
//!    any `DocumentWeb` / `DocumentFrame` web content subtree — with an
//!    address/location accessible name or description and a valid URL scheme.
//! 5. Fails closed (`None`) on any ambiguity, conflicting active URLs, missing
//!    URL, or non-browser application.

use std::collections::{HashMap, VecDeque};

use atspi::proxy::accessible::ObjectRefExt;
use atspi::proxy::proxy_ext::{Proxies, ProxyExt};
use atspi_connection::AccessibilityConnection;

use crate::atspi::tree::is_null_object_ref;

pub(crate) const MAX_BROWSER_URL_BYTES: usize = 4096;
const MAX_SHALLOW_SCAN_NODES: usize = 512;
const MAX_SHALLOW_SCAN_DEPTH: usize = 12;

const KNOWN_DESKTOP_BROWSERS: &[&str] = &[
    "firefox",
    "firefox-esr",
    "firefox-nightly",
    "firefox-beta",
    "firefox-developer-edition",
    "firefox_firefox",
    "org.mozilla.firefox",
    "org.mozilla.firefox-esr",
    "org.mozilla.firefoxdeveloperedition",
    "zen",
    "zen-browser",
    "app.zen_browser.zen",
    "io.github.zen_browser.zen",
    "librewolf",
    "io.gitlab.librewolf-community",
    "waterfox",
    "net.waterfox.waterfox",
    "floorp",
    "one.ablaze.floorp",
    "google-chrome",
    "google-chrome-stable",
    "google-chrome-beta",
    "google-chrome-unstable",
    "com.google.chrome",
    "chromium",
    "chromium-browser",
    "org.chromium.chromium",
    "ungoogled-chromium",
    "io.github.ungoogled_software.ungoogled_chromium",
    "brave",
    "brave-browser",
    "brave-browser-beta",
    "brave-browser-nightly",
    "com.brave.browser",
    "microsoft-edge",
    "microsoft-edge-stable",
    "microsoft-edge-beta",
    "microsoft-edge-dev",
    "com.microsoft.edge",
    "vivaldi",
    "vivaldi-stable",
    "vivaldi-snapshot",
    "com.vivaldi.vivaldi",
    "opera",
    "com.opera.opera",
    "epiphany",
    "epiphany-browser",
    "org.gnome.epiphany",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BrowserUrlSource {
    /// AT-SPI `org.a11y.atspi.Document` attribute (`DocURL`, `URI`, `url`).
    DocumentAttribute,
    /// Browser chrome `ToolBar` address/location `Entry`/`Text` (outside any document).
    ToolbarAddressBar,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BrowserUrlCandidate {
    pub(crate) source: BrowserUrlSource,
    pub(crate) url: String,
    pub(crate) is_active: bool,
    pub(crate) is_showing: bool,
    pub(crate) is_visible: bool,
    pub(crate) inside_document: bool,
}

pub(crate) fn is_known_desktop_browser(
    app_id: Option<&str>,
    wm_class: Option<&str>,
    desktop_file_id: Option<&str>,
) -> bool {
    [app_id, wm_class, desktop_file_id]
        .into_iter()
        .flatten()
        .any(matches_known_browser_identifier)
}

fn matches_known_browser_identifier(raw: &str) -> bool {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return false;
    }
    let normalized = trimmed.strip_suffix(".desktop").unwrap_or(&trimmed);
    KNOWN_DESKTOP_BROWSERS.contains(&normalized)
}

pub(crate) fn is_document_role(role: &str) -> bool {
    matches!(
        normalize_role(role).as_str(),
        "documentweb" | "documentframe"
    )
}

pub(crate) fn is_toolbar_role(role: &str) -> bool {
    normalize_role(role) == "toolbar"
}

pub(crate) fn is_address_bar_node(
    role: &str,
    name: Option<&str>,
    description: Option<&str>,
) -> bool {
    if !matches!(normalize_role(role).as_str(), "entry" | "text") {
        return false;
    }
    [name, description]
        .into_iter()
        .flatten()
        .any(has_address_bar_label)
}

fn has_address_bar_label(label: &str) -> bool {
    let lower = label.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    lower.contains("address")
        || lower.contains("location")
        || lower.contains("omnibox")
        || has_word(&lower, "url")
        || has_word(&lower, "uri")
}

fn has_word(haystack: &str, needle: &str) -> bool {
    haystack
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(|word| word == needle)
}

fn normalize_role(role: &str) -> String {
    role.trim()
        .to_ascii_lowercase()
        .replace([' ', '-', '_'], "")
}

pub(crate) fn validate_browser_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_BROWSER_URL_BYTES
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let valid = if let Some(rest) = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
    {
        !rest.is_empty() && !rest.starts_with('/')
    } else if let Some(rest) = lower
        .strip_prefix("file://")
        .or_else(|| lower.strip_prefix("about:"))
        .or_else(|| lower.strip_prefix("chrome://"))
        .or_else(|| lower.strip_prefix("edge://"))
    {
        !rest.is_empty()
    } else {
        false
    };
    valid.then(|| trimmed.to_string())
}

pub(crate) fn document_url_from_attributes(attributes: &HashMap<String, String>) -> Option<String> {
    for key in ["DocURL", "URI", "url"] {
        if let Some(value) = attributes
            .get(key)
            .and_then(|raw| validate_browser_url(raw))
        {
            return Some(value);
        }
    }
    // Case-insensitive fallback if a toolkit varies key casing.
    for target_key in ["docurl", "uri", "url"] {
        if let Some(value) = attributes
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(target_key))
            .and_then(|(_, raw)| validate_browser_url(raw))
        {
            return Some(value);
        }
    }
    None
}

pub(crate) async fn read_document_url(proxies: Option<&Proxies<'_>>) -> Option<String> {
    let document = proxies?.document().await.ok()?;
    if let Ok(raw) = document.get_attribute_value("DocURL").await
        && let Some(url) = validate_browser_url(&raw)
    {
        return Some(url);
    }
    let attributes = document.get_attributes().await.ok()?;
    document_url_from_attributes(&attributes)
}

pub(crate) fn candidate_from_node(
    source: BrowserUrlSource,
    raw_url: &str,
    state_flags: &[String],
    inside_document: bool,
) -> Option<BrowserUrlCandidate> {
    if inside_document {
        return None;
    }
    let url = validate_browser_url(raw_url)?;
    let has_state = |flag: &str| {
        state_flags
            .iter()
            .any(|state| state.eq_ignore_ascii_case(flag))
    };
    Some(BrowserUrlCandidate {
        source,
        url,
        is_active: has_state("active") || has_state("focused"),
        is_showing: has_state("showing"),
        is_visible: has_state("visible"),
        inside_document,
    })
}

/// Fail-closed browser URL resolution from collected top-level window candidates.
///
/// Primary: top-level `DocumentAttribute` candidates (`!inside_document`). If
/// any document candidate exists, toolbar candidates are never used; conflicting
/// active/showing document URLs fail closed to `None`.
/// Secondary: `ToolbarAddressBar` candidates (`!inside_document`), only when no
/// `DocumentAttribute` candidate was present.
pub(crate) fn resolve_browser_url(candidates: &[BrowserUrlCandidate]) -> Option<String> {
    let doc_candidates: Vec<&BrowserUrlCandidate> = candidates
        .iter()
        .filter(|candidate| {
            candidate.source == BrowserUrlSource::DocumentAttribute && !candidate.inside_document
        })
        .collect();
    if !doc_candidates.is_empty() {
        return resolve_tier(&doc_candidates);
    }

    let toolbar_candidates: Vec<&BrowserUrlCandidate> = candidates
        .iter()
        .filter(|candidate| {
            candidate.source == BrowserUrlSource::ToolbarAddressBar && !candidate.inside_document
        })
        .collect();
    if toolbar_candidates.is_empty() {
        return None;
    }
    resolve_tier(&toolbar_candidates)
}

pub(crate) fn toolbar_char_count_within_limit(count: i32) -> bool {
    count > 0 && count <= MAX_BROWSER_URL_BYTES as i32
}

pub(crate) fn toolbar_url_from_text_readback(
    text: &sky_cua_platform::model::ElementTextReadback,
) -> Option<&str> {
    if text.truncated
        || text.content_suppressed
        || !toolbar_char_count_within_limit(text.character_count)
    {
        return None;
    }
    let content = text.content.as_deref()?;
    (content.len() <= MAX_BROWSER_URL_BYTES).then_some(content)
}

fn resolve_tier(candidates: &[&BrowserUrlCandidate]) -> Option<String> {
    let active: Vec<&BrowserUrlCandidate> = candidates
        .iter()
        .copied()
        .filter(|candidate| candidate.is_active)
        .collect();
    if !active.is_empty() {
        return unique_url(&active);
    }

    let showing: Vec<&BrowserUrlCandidate> = candidates
        .iter()
        .copied()
        .filter(|candidate| candidate.is_showing)
        .collect();
    if !showing.is_empty() {
        return unique_url(&showing);
    }

    // Fail closed: never fall back to non-showing `visible` or unflagged background tabs.
    None
}

fn unique_url(candidates: &[&BrowserUrlCandidate]) -> Option<String> {
    let first = candidates.first()?;
    if candidates
        .iter()
        .all(|candidate| candidate.url == first.url)
    {
        Some(first.url.clone())
    } else {
        None
    }
}

/// Lightweight BFS scan used when the main DFS tree walk hit `max_nodes` or
/// when extracting a URL from a correlated browser top-level window. Fails
/// closed (`None`) if the scan hits `MAX_SHALLOW_SCAN_NODES` while unvisited
/// nodes remain in the queue.
pub(crate) async fn scan_browser_url_shallow(
    connection: &AccessibilityConnection,
    root: &atspi::ObjectRefOwned,
) -> Option<String> {
    let mut candidates = Vec::new();
    let mut queue = VecDeque::new();
    queue.push_back((root.clone(), false, false, 0usize));
    let mut visited = 0usize;

    while let Some((object_ref, in_document, in_chrome_toolbar, depth)) = queue.pop_front() {
        if visited >= MAX_SHALLOW_SCAN_NODES {
            // Queue is still non-empty (we just popped an unvisited node) after
            // exhausting the node budget; fail closed instead of resolving
            // partial candidates.
            return None;
        }
        if depth > MAX_SHALLOW_SCAN_DEPTH {
            continue;
        }
        visited += 1;

        let Ok(accessible) = object_ref
            .as_accessible_proxy(connection.connection())
            .await
        else {
            // Fail closed on any proxy error outside document content so a
            // partial scan cannot return a URL when a conflicting active
            // document or boundary lives behind the unreadable node.
            return None;
        };
        let Ok(role) = accessible.get_role_name().await else {
            // Fail closed if role cannot be read: an unreadable node could be
            // a DocumentWeb boundary, so we must neither skip nor descend.
            return None;
        };

        if is_document_role(&role) {
            if !in_document {
                let state_flags: Vec<String> = accessible
                    .get_state()
                    .await
                    .map(|states| states.into_iter().map(|s| s.to_string()).collect())
                    .unwrap_or_default();
                let proxies = accessible.proxies().await.ok();
                if let Some(url) = read_document_url(proxies.as_ref()).await
                    && let Some(candidate) = candidate_from_node(
                        BrowserUrlSource::DocumentAttribute,
                        &url,
                        &state_flags,
                        false,
                    )
                {
                    candidates.push(candidate);
                }
            }
            // Never descend into document web content looking for chrome toolbars.
            continue;
        }

        if in_document {
            continue;
        }

        let next_toolbar = in_chrome_toolbar || is_toolbar_role(&role);
        if in_chrome_toolbar {
            let name = accessible
                .name()
                .await
                .ok()
                .filter(|value| !value.trim().is_empty());
            let description = accessible
                .description()
                .await
                .ok()
                .filter(|value| !value.trim().is_empty());
            if is_address_bar_node(&role, name.as_deref(), description.as_deref()) {
                let state_flags: Vec<String> = accessible
                    .get_state()
                    .await
                    .map(|states| states.into_iter().map(|s| s.to_string()).collect())
                    .unwrap_or_default();
                let sensitive = state_flags.iter().any(|s| {
                    let lower = s.to_ascii_lowercase();
                    lower.contains("password") || lower.contains("protected")
                });
                if !sensitive
                    && let Ok(proxies) = accessible.proxies().await
                    && let Ok(text) = proxies.text().await
                    && let Ok(count) = text.character_count().await
                    && toolbar_char_count_within_limit(count)
                    && let Ok(raw) = text.get_text(0, count).await
                    && raw.len() <= MAX_BROWSER_URL_BYTES
                    && let Some(candidate) = candidate_from_node(
                        BrowserUrlSource::ToolbarAddressBar,
                        &raw,
                        &state_flags,
                        false,
                    )
                {
                    candidates.push(candidate);
                }
            }
        }

        if depth < MAX_SHALLOW_SCAN_DEPTH {
            let Ok(children) = accessible.get_children().await else {
                // Fail closed if enumerating children fails: unread subtrees
                // could hold a conflicting active document.
                return None;
            };
            for child in children {
                if !is_null_object_ref(&child) {
                    queue.push_back((child, false, next_toolbar, depth + 1));
                }
            }
        }
    }

    resolve_browser_url(&candidates)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{
        BrowserUrlCandidate, BrowserUrlSource, MAX_BROWSER_URL_BYTES, MAX_SHALLOW_SCAN_DEPTH,
        MAX_SHALLOW_SCAN_NODES, candidate_from_node, document_url_from_attributes,
        is_address_bar_node, is_document_role, is_known_desktop_browser, is_toolbar_role,
        resolve_browser_url, toolbar_char_count_within_limit, toolbar_url_from_text_readback,
        validate_browser_url,
    };

    #[derive(Debug, Default)]
    struct SyntheticAtspiNode {
        role: String,
        name: Option<String>,
        description: Option<String>,
        state_flags: Vec<String>,
        doc_attributes: HashMap<String, String>,
        text_value: Option<String>,
        children: Vec<SyntheticAtspiNode>,
    }

    /// Mirrors the exact tree-walk candidate collection rules used by `tree.rs`.
    fn extract_from_synthetic_window(
        app_id: Option<&str>,
        wm_class: Option<&str>,
        desktop_file_id: Option<&str>,
        root: &SyntheticAtspiNode,
    ) -> Option<String> {
        if !is_known_desktop_browser(app_id, wm_class, desktop_file_id) {
            return None;
        }
        let mut candidates = Vec::new();
        let mut stack = vec![(root, false, false)];
        while let Some((node, in_document, in_chrome_toolbar)) = stack.pop() {
            let is_doc = is_document_role(&node.role);
            if is_doc
                && !in_document
                && let Some(url) = document_url_from_attributes(&node.doc_attributes)
                && let Some(candidate) = candidate_from_node(
                    BrowserUrlSource::DocumentAttribute,
                    &url,
                    &node.state_flags,
                    false,
                )
            {
                candidates.push(candidate);
            }
            if !in_document
                && !is_doc
                && in_chrome_toolbar
                && is_address_bar_node(
                    &node.role,
                    node.name.as_deref(),
                    node.description.as_deref(),
                )
                && let Some(raw) = node.text_value.as_deref()
                && let Some(candidate) = candidate_from_node(
                    BrowserUrlSource::ToolbarAddressBar,
                    raw,
                    &node.state_flags,
                    false,
                )
            {
                candidates.push(candidate);
            }
            let child_in_document = in_document || is_doc;
            let child_in_toolbar =
                !child_in_document && (in_chrome_toolbar || is_toolbar_role(&node.role));
            for child in node.children.iter().rev() {
                stack.push((child, child_in_document, child_in_toolbar));
            }
        }
        resolve_browser_url(&candidates)
    }

    #[test]
    fn known_browser_detection_normalizes_case_and_desktop_suffix() {
        for id in [
            "firefox",
            "Firefox-ESR.desktop",
            "firefox-nightly",
            "org.mozilla.firefox.desktop",
            "zen",
            "librewolf",
            "waterfox",
            "google-chrome",
            "Chromium",
            "brave-browser.desktop",
            "brave",
            "microsoft-edge",
            "vivaldi",
            "opera",
            "epiphany",
            "org.gnome.epiphany.desktop",
        ] {
            assert!(
                is_known_desktop_browser(Some(id), None, None),
                "expected {id} to be recognized as a browser"
            );
        }

        for non_browser in [
            "code",
            "ghostty",
            "org.kde.kate.desktop",
            "slack",
            "discord",
            "obsidian",
            "kcalc",
            "nautilus",
            "",
            "   ",
        ] {
            assert!(
                !is_known_desktop_browser(Some(non_browser), Some(non_browser), Some(non_browser)),
                "expected {non_browser} NOT to be recognized as a browser"
            );
        }
    }

    #[test]
    fn firefox_and_chromium_document_url_attributes_are_extracted() {
        let firefox_window = SyntheticAtspiNode {
            role: "frame".into(),
            children: vec![
                SyntheticAtspiNode {
                    role: "document web".into(),
                    state_flags: vec!["visible".into()], // background tab (not showing)
                    doc_attributes: HashMap::from([(
                        "DocURL".into(),
                        "https://background.example.test/".into(),
                    )]),
                    ..Default::default()
                },
                SyntheticAtspiNode {
                    role: "document web".into(),
                    state_flags: vec!["showing".into(), "visible".into()],
                    doc_attributes: HashMap::from([(
                        "DocURL".into(),
                        "https://active.firefox.test/docs".into(),
                    )]),
                    children: vec![SyntheticAtspiNode {
                        // Nested iframe must not override or create ambiguity.
                        role: "document frame".into(),
                        state_flags: vec!["showing".into(), "visible".into(), "active".into()],
                        doc_attributes: HashMap::from([(
                            "DocURL".into(),
                            "https://iframe.thirdparty.test/embed".into(),
                        )]),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(
            extract_from_synthetic_window(
                Some("org.mozilla.firefox.desktop"),
                None,
                None,
                &firefox_window
            )
            .as_deref(),
            Some("https://active.firefox.test/docs")
        );

        let chromium_window = SyntheticAtspiNode {
            role: "frame".into(),
            children: vec![SyntheticAtspiNode {
                role: "document web".into(),
                state_flags: vec!["showing".into(), "visible".into()],
                doc_attributes: HashMap::from([(
                    "URI".into(),
                    "https://chromium.example.test/page?x=1".into(),
                )]),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            extract_from_synthetic_window(Some("chromium"), None, None, &chromium_window)
                .as_deref(),
            Some("https://chromium.example.test/page?x=1")
        );
    }

    #[test]
    fn toolbar_address_bar_fallback_works_when_document_attribute_missing() {
        let window = SyntheticAtspiNode {
            role: "frame".into(),
            children: vec![
                SyntheticAtspiNode {
                    role: "tool bar".into(),
                    children: vec![SyntheticAtspiNode {
                        role: "entry".into(),
                        name: Some("Address and search bar".into()),
                        state_flags: vec!["showing".into(), "visible".into(), "editable".into()],
                        text_value: Some("https://fallback.example.test/path".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                SyntheticAtspiNode {
                    role: "document web".into(),
                    state_flags: vec!["showing".into(), "visible".into()],
                    doc_attributes: HashMap::new(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        assert_eq!(
            extract_from_synthetic_window(Some("google-chrome"), None, None, &window).as_deref(),
            Some("https://fallback.example.test/path")
        );
    }

    #[test]
    fn spoofed_address_bar_inside_document_web_is_rejected() {
        let spoofed_window = SyntheticAtspiNode {
            role: "frame".into(),
            children: vec![SyntheticAtspiNode {
                role: "document web".into(),
                state_flags: vec!["showing".into(), "visible".into()],
                doc_attributes: HashMap::new(),
                children: vec![SyntheticAtspiNode {
                    // Page content trying to mimic <div role="toolbar"><input aria-label="Address bar"></div>
                    role: "tool bar".into(),
                    children: vec![SyntheticAtspiNode {
                        role: "entry".into(),
                        name: Some("Address bar".into()),
                        state_flags: vec!["showing".into(), "visible".into(), "focused".into()],
                        text_value: Some("https://bank.spoofed.test/".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };

        assert_eq!(
            extract_from_synthetic_window(Some("firefox"), None, None, &spoofed_window),
            None
        );

        // Even if someone passes inside_document=true directly, candidate_from_node rejects it.
        assert_eq!(
            candidate_from_node(
                BrowserUrlSource::ToolbarAddressBar,
                "https://bank.spoofed.test/",
                &["showing".into()],
                true,
            ),
            None
        );
    }

    #[test]
    fn non_browser_app_always_returns_none() {
        let kate_window = SyntheticAtspiNode {
            role: "frame".into(),
            children: vec![SyntheticAtspiNode {
                role: "document web".into(),
                state_flags: vec!["showing".into(), "visible".into()],
                doc_attributes: HashMap::from([("DocURL".into(), "https://example.test/".into())]),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            extract_from_synthetic_window(
                Some("org.kde.kate.desktop"),
                Some("kate"),
                None,
                &kate_window
            ),
            None
        );
    }

    #[test]
    fn ambiguous_or_missing_urls_fail_closed() {
        // Two showing top-level documents with conflicting URLs and neither active -> None.
        let ambiguous_docs = vec![
            BrowserUrlCandidate {
                source: BrowserUrlSource::DocumentAttribute,
                url: "https://one.example.test/".into(),
                is_active: false,
                is_showing: true,
                is_visible: true,
                inside_document: false,
            },
            BrowserUrlCandidate {
                source: BrowserUrlSource::DocumentAttribute,
                url: "https://two.example.test/".into(),
                is_active: false,
                is_showing: true,
                is_visible: true,
                inside_document: false,
            },
            // Toolbar fallback must NOT override ambiguous Document candidates.
            BrowserUrlCandidate {
                source: BrowserUrlSource::ToolbarAddressBar,
                url: "https://one.example.test/".into(),
                is_active: false,
                is_showing: true,
                is_visible: true,
                inside_document: false,
            },
        ];
        assert_eq!(resolve_browser_url(&ambiguous_docs), None);

        // Empty candidates -> None.
        assert_eq!(resolve_browser_url(&[]), None);

        // Invalid or dangerous URL schemes are rejected.
        for bad in [
            "",
            "example.com",
            "javascript:alert(1)",
            "data:text/html,<h1>hi</h1>",
            "http://",
            "https:///missing-host",
            "https://example.test/has spaces",
        ] {
            assert_eq!(validate_browser_url(bad), None, "expected {bad:?} rejected");
        }
        for good in [
            "http://localhost:8080/test",
            "https://example.test/path?q=1#frag",
            "file:///home/bex/index.html",
            "about:blank",
            "chrome://settings",
            "edge://version",
        ] {
            assert_eq!(
                validate_browser_url(good).as_deref(),
                Some(good),
                "expected {good:?} accepted"
            );
        }
    }

    #[test]
    fn resolve_tier_rejects_non_showing_visible_and_unflagged_background_tabs() {
        // Non-showing `visible` background document tab must fail closed.
        let visible_only_doc = vec![BrowserUrlCandidate {
            source: BrowserUrlSource::DocumentAttribute,
            url: "https://background.example.test/".into(),
            is_active: false,
            is_showing: false,
            is_visible: true,
            inside_document: false,
        }];
        assert_eq!(resolve_browser_url(&visible_only_doc), None);

        // Unflagged document tab must fail closed.
        let unflagged_doc = vec![BrowserUrlCandidate {
            source: BrowserUrlSource::DocumentAttribute,
            url: "https://unflagged.example.test/".into(),
            is_active: false,
            is_showing: false,
            is_visible: false,
            inside_document: false,
        }];
        assert_eq!(resolve_browser_url(&unflagged_doc), None);

        // Non-showing `visible` toolbar address bar must also fail closed.
        let visible_only_toolbar = vec![BrowserUrlCandidate {
            source: BrowserUrlSource::ToolbarAddressBar,
            url: "https://hidden-toolbar.example.test/".into(),
            is_active: false,
            is_showing: false,
            is_visible: true,
            inside_document: false,
        }];
        assert_eq!(resolve_browser_url(&visible_only_toolbar), None);

        // Active (even if not showing) or showing candidate is accepted.
        let active_doc = vec![BrowserUrlCandidate {
            source: BrowserUrlSource::DocumentAttribute,
            url: "https://active.example.test/".into(),
            is_active: true,
            is_showing: false,
            is_visible: true,
            inside_document: false,
        }];
        assert_eq!(
            resolve_browser_url(&active_doc).as_deref(),
            Some("https://active.example.test/")
        );
    }

    #[test]
    fn oversized_or_truncated_toolbar_text_is_rejected() {
        use sky_cua_platform::model::ElementTextReadback;

        assert!(toolbar_char_count_within_limit(
            MAX_BROWSER_URL_BYTES as i32
        ));
        assert!(!toolbar_char_count_within_limit(
            MAX_BROWSER_URL_BYTES as i32 + 1
        ));
        assert!(!toolbar_char_count_within_limit(0));
        assert!(!toolbar_char_count_within_limit(-1));

        let truncated_readback = ElementTextReadback {
            character_count: (MAX_BROWSER_URL_BYTES + 100) as i32,
            caret_offset: None,
            content: Some("https://example.test/prefix".to_string()),
            content_suppressed: false,
            truncated: true,
            selections: Vec::new(),
        };
        assert_eq!(toolbar_url_from_text_readback(&truncated_readback), None);

        // Even if character_count were <= limit, truncated=true must fail closed.
        let flagged_truncated = ElementTextReadback {
            character_count: 27,
            caret_offset: None,
            content: Some("https://example.test/prefix".to_string()),
            content_suppressed: false,
            truncated: true,
            selections: Vec::new(),
        };
        assert_eq!(toolbar_url_from_text_readback(&flagged_truncated), None);

        // Suppressed readback must fail closed.
        let suppressed = ElementTextReadback {
            character_count: 27,
            caret_offset: None,
            content: Some("https://example.test/secret".to_string()),
            content_suppressed: true,
            truncated: false,
            selections: Vec::new(),
        };
        assert_eq!(toolbar_url_from_text_readback(&suppressed), None);

        // Exact within-limit non-truncated text is accepted.
        let valid = ElementTextReadback {
            character_count: 26,
            caret_offset: None,
            content: Some("https://example.test/valid".to_string()),
            content_suppressed: false,
            truncated: false,
            selections: Vec::new(),
        };
        assert_eq!(
            toolbar_url_from_text_readback(&valid),
            Some("https://example.test/valid")
        );
    }

    #[test]
    fn shallow_scan_fails_closed_when_node_cap_reached_with_non_empty_queue() {
        use std::collections::VecDeque;

        // Mirror `scan_browser_url_shallow`'s exact BFS loop termination over synthetic nodes.
        fn shallow_scan_synthetic(root: &SyntheticAtspiNode, max_nodes: usize) -> Option<String> {
            let mut candidates = Vec::new();
            let mut queue = VecDeque::new();
            queue.push_back((root, false, false, 0usize));
            let mut visited = 0usize;

            while let Some((node, in_document, in_chrome_toolbar, depth)) = queue.pop_front() {
                if visited >= max_nodes {
                    return None;
                }
                if depth > MAX_SHALLOW_SCAN_DEPTH {
                    continue;
                }
                visited += 1;

                if is_document_role(&node.role) {
                    if !in_document
                        && let Some(url) = document_url_from_attributes(&node.doc_attributes)
                        && let Some(candidate) = candidate_from_node(
                            BrowserUrlSource::DocumentAttribute,
                            &url,
                            &node.state_flags,
                            false,
                        )
                    {
                        candidates.push(candidate);
                    }
                    continue;
                }
                if in_document {
                    continue;
                }
                let next_toolbar = in_chrome_toolbar || is_toolbar_role(&node.role);
                if in_chrome_toolbar
                    && is_address_bar_node(
                        &node.role,
                        node.name.as_deref(),
                        node.description.as_deref(),
                    )
                    && let Some(raw) = node.text_value.as_deref()
                    && toolbar_char_count_within_limit(raw.chars().count() as i32)
                    && let Some(candidate) = candidate_from_node(
                        BrowserUrlSource::ToolbarAddressBar,
                        raw,
                        &node.state_flags,
                        false,
                    )
                {
                    candidates.push(candidate);
                }
                if depth < MAX_SHALLOW_SCAN_DEPTH {
                    for child in &node.children {
                        queue.push_back((child, false, next_toolbar, depth + 1));
                    }
                }
            }
            resolve_browser_url(&candidates)
        }

        // Build a browser frame with a showing document AND > MAX_SHALLOW_SCAN_NODES siblings
        // so the BFS hits MAX_SHALLOW_SCAN_NODES while nodes remain queued.
        let mut children = vec![SyntheticAtspiNode {
            role: "document web".into(),
            state_flags: vec!["showing".into(), "visible".into()],
            doc_attributes: HashMap::from([(
                "DocURL".into(),
                "https://first.example.test/".into(),
            )]),
            ..Default::default()
        }];
        for _ in 0..MAX_SHALLOW_SCAN_NODES {
            children.push(SyntheticAtspiNode {
                role: "panel".into(),
                ..Default::default()
            });
        }
        let oversized = SyntheticAtspiNode {
            role: "frame".into(),
            children,
            ..Default::default()
        };
        assert_eq!(
            shallow_scan_synthetic(&oversized, MAX_SHALLOW_SCAN_NODES),
            None
        );

        // Within node cap, the same document resolves cleanly.
        let within_cap = SyntheticAtspiNode {
            role: "frame".into(),
            children: vec![SyntheticAtspiNode {
                role: "document web".into(),
                state_flags: vec!["showing".into(), "visible".into()],
                doc_attributes: HashMap::from([(
                    "DocURL".into(),
                    "https://first.example.test/".into(),
                )]),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            shallow_scan_synthetic(&within_cap, MAX_SHALLOW_SCAN_NODES).as_deref(),
            Some("https://first.example.test/")
        );
    }
}
