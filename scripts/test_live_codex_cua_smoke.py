"""Loopback evidence must establish browser actions independently of agent claims."""

from urllib.request import urlopen

from live_codex_cua_smoke import (
    _ground_truth,
    browser_fixture_html,
    build_prompt,
    serve_html_fixture,
)


def test_browser_marker_and_viewport_scroll_require_page_evidence() -> None:
    evidence: dict[str, str] = {}

    def failures() -> list[str]:
        return _ground_truth(
            state={},
            browser_evidence=evidence,
            message={"browser_marker_text": "typed", "vision_token": "CUA-TEST"},
            token="CUA-TEST",
            entry_sentinel="entry",
            browser_sentinel="typed",
        )[1]

    with serve_html_fixture(browser_fixture_html("CUA-TEST"), evidence) as page:
        assert {"browser_marker_matches", "browser_scrolled"} <= set(failures())
        with urlopen(page, timeout=5) as response:
            html = response.read()
        assert b"height:100vh" in html and b"fillText" in html
        base = page.removesuffix("/cua.html")
        for path, data in [("/marker", b"typed"), ("/scroll", b"yes")]:
            with urlopen(base + path, data=data, timeout=5) as response:
                assert response.status == 204
        assert not {"browser_marker_matches", "browser_scrolled", "vision_token_matches"} & set(
            failures()
        )


def test_prompt_requires_all_scored_input_methods() -> None:
    prompt = build_prompt(
        window_title="test",
        fixture_url="about:blank",
        entry_sentinel="entry",
        browser_sentinel="marker",
    )
    assert "or click Submit" not in prompt
    assert "desktop_keyboard type_text" in prompt and "desktop_set_value" in prompt
    assert "or click then" not in prompt
