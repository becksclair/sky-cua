"""Synthetic ledgers check that speed never masks an incorrect delivery."""

from macos_qa.timing import Row, score, summary, web_receipt


def test_native_timing_rejects_bad_receipts() -> None:
    trial: Row = {
        "engine": "chromium",
        "layout": "US",
        "route": "window",
        "op": "click",
        "web": True,
        "gap": "hold",
        "ms": 12,
        "dispatch": 100,
        "held": False,
        "posts": [(13, 110), (1, 200), (2, 12_000_200), (13, 12_000_300)],
    }
    events: list[Row] = [
        {"kind": "d1", "ns": 400},
        {"kind": "u1", "ns": 13_000_000},
        {"kind": "c1", "ns": 13_000_050},
        {"kind": "effect", "ns": 13_000_100},
    ]
    good = score(trial, events, 0)
    assert good["ok"] and good["spacing"] == [12] and good["accept"] == 13
    failures = [
        score(trial, events[:-1], 0),
        score(trial, [*events, events[-1]], 0),
        score(trial, [events[1], events[0], *events[2:]], 0),
        score(trial, events, 1),
        score({**trial, "held": True}, events, 0),
        score({**trial, "posts": []}, events, 0),
    ]
    assert not any(row["ok"] for row in failures)
    (group,) = summary([good, *failures])
    assert group["passed"] == 1 and group["n"] == 7
    assert group["missing"] == group["extra"] == group["redirected"] == group["held"] == 1
    assert group["p50"] == group["p95"] == 13


def test_browser_title_round_trip_keeps_every_callback_in_order() -> None:
    count, events = web_receipt("SkyTarget ledger 1 1z d1Za u1Zb c1Zb effectZc - Brave", -500)
    assert count == 1
    assert [row["kind"] for row in events] == ["d1", "u1", "c1", "effect"]
    assert [row["ns"] for row in events] == [80500, 81500, 81500, 82500]
