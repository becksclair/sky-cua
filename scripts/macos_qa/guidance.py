"""Live macOS public guidance verification in the disposable Sky Box guest (#180).

Exercises the public `mac.guidance.v1` contract end-to-end through the real
`sky-cua-service` daemon, `sky-cua-overlay-host`, `sky-cua-client mac-guidance`
CLI, `desktop_guidance` MCP tool, and socket RPC:

- Guide-only capability works without any mutation grant or operator session.
- Marks paint and clear cleanly with p50/p95 first-paint and clear latencies.
- Independent CGWindowList witness confirms `sky-cua-overlay-host` panel is
  stacked above `Target` while marks are painted and absent after clear/close.
- Click-through and non-activating: zero focus steal, zero spurious fixture
  input, and a deliberate user click through a visible mark lands on `Target`.
- Cross-session isolation: foreign caller/token cannot mutate, clear, or read
  the owner's marks.
- Pending-decision marks are feedback-only and clear immediately on resolution.
- #132 capture exclusion: tightly bracketed window (`appshot_capture`) and
  whole-display (`screenshot`) model captures contain zero guidance pixels in
  the marked region while the overlay host + CGWindowList confirm the mark is
  presented on screen.
"""

from __future__ import annotations

import json
import platform
import struct
import subprocess
import time
from contextlib import ExitStack
from pathlib import Path
from typing import Any

from macos_qa.appshot import rpc
from macos_qa.delivery import Desktop, Payload, daemon, save
from macos_qa.overlay import HOST, labelled, lines
from macos_qa.probes import (
    BUILD,
    CONTROL,
    EVIDENCE,
    held,
    let_sharing_notice_pass,
    process,
    sample,
    wait_for,
)

FIXTURE = str(BUILD / "OverlayFixture")
CLIENT = str(BUILD / "sky-cua-client")
LATENCY_SAMPLES = 8


def _percentile_ms(samples_us: list[int], pct: float) -> float:
    ordered = sorted(samples_us)
    assert ordered, "latency sample list must be non-empty"
    idx = min(len(ordered) - 1, max(0, round((pct / 100.0) * (len(ordered) - 1))))
    return round(ordered[idx] / 1000.0, 2)


def _cli(env: dict[str, str], *args: str) -> Payload:
    run = subprocess.run(
        [CLIENT, *args],
        env=env,
        capture_output=True,
        text=True,
        timeout=20,
        check=False,
    )
    if not run.stdout.strip():
        raise AssertionError(
            f"sky-cua-client exited {run.returncode} with empty stdout: {run.stderr}"
        )
    payload: Payload = json.loads(run.stdout)
    assert run.returncode == 0, (run.returncode, payload, run.stderr)
    return payload


def _decode_bmp(path: Path) -> tuple[int, int, int, bytes]:
    """Decode an uncompressed 24/32-bit BMP produced by `sips -s format bmp`."""
    raw = path.read_bytes()
    assert raw[:2] == b"BM", f"not a BMP file: {path}"
    pixel_offset = struct.unpack_from("<I", raw, 10)[0]
    width, height = struct.unpack_from("<ii", raw, 18)
    bpp = struct.unpack_from("<H", raw, 28)[0]
    compression = struct.unpack_from("<I", raw, 30)[0]
    assert bpp in (24, 32) and compression in (0, 3), (bpp, compression)
    abs_h = abs(height)
    stride = ((width * (bpp // 8) + 3) // 4) * 4
    bytes_per_px = bpp // 8
    rows: list[bytes] = []
    for row_idx in range(abs_h):
        # Positive BMP height is bottom-up; flip to top-down.
        src_row = (abs_h - 1 - row_idx) if height > 0 else row_idx
        start = pixel_offset + src_row * stride
        rows.append(raw[start : start + width * bytes_per_px])
    return width, abs_h, bytes_per_px, b"".join(rows)


def _to_bmp(image_path: Path, out_bmp: Path) -> tuple[int, int, int, bytes]:
    subprocess.run(
        ["sips", "-s", "format", "bmp", str(image_path), "--out", str(out_bmp)],
        check=True,
        capture_output=True,
        timeout=15,
    )
    return _decode_bmp(out_bmp)


def _region_diff(
    a_path: Path,
    b_path: Path,
    tag: str,
    crop_norm: tuple[float, float, float, float] = (0.0, 0.0, 1.0, 1.0),
    channel_threshold: int = 8,
) -> dict[str, Any]:
    """Compare two captures inside normalized box `(x0, y0, x1, y1)`."""
    wa, ha, bppa, bufa = _to_bmp(a_path, EVIDENCE / f"{tag}-a.bmp")
    wb, hb, bppb, bufb = _to_bmp(b_path, EVIDENCE / f"{tag}-b.bmp")
    assert (wa, ha) == (wb, hb), ((wa, ha), (wb, hb))
    x0 = max(0, min(wa, int(wa * crop_norm[0])))
    y0 = max(0, min(ha, int(ha * crop_norm[1])))
    x1 = max(x0 + 1, min(wa, int(wa * crop_norm[2])))
    y1 = max(y0 + 1, min(ha, int(ha * crop_norm[3])))

    diff_pixels = 0
    max_delta = 0
    for y in range(y0, y1):
        row_a = y * wa * bppa
        row_b = y * wb * bppb
        for x in range(x0, x1):
            pa = row_a + x * bppa
            pb = row_b + x * bppb
            delta = max(
                abs(bufa[pa] - bufb[pb]),
                abs(bufa[pa + 1] - bufb[pb + 1]),
                abs(bufa[pa + 2] - bufb[pb + 2]),
            )
            if delta > max_delta:
                max_delta = delta
            if delta > channel_threshold:
                diff_pixels += 1
    return {
        "width": wa,
        "height": ha,
        "crop_px": [x0, y0, x1, y1],
        "diff_pixels": diff_pixels,
        "max_channel_delta": max_delta,
    }


def _matching_clean_window(
    endpoint: Path, pid: int, window: int, active: Path, attempts: int = 12
) -> dict[str, Any]:
    """Compare the active capture with clean ones until one has the same caret phase.

    Target's text field has a blinking caret, so a single clean capture differs from the
    active one half of the time. The panel is gone here, so a mark that leaked into the
    active capture differs from every clean one.
    """
    best: dict[str, Any] = {}
    for attempt in range(1, attempts + 1):
        clean = rpc(
            endpoint,
            "appshot_capture",
            request_id=f"guidance-win-clean-{attempt}",
            target={"pid": pid, "window_id": str(window)},
            flags={"include_ax_text": False},
        )
        assert clean["type"] == "appshot_capture", clean
        diff = _region_diff(active, Path(clean["result"]["image"]["path"]), "guidance-window")
        if not best or diff["diff_pixels"] < best["diff_pixels"]:
            best = {**diff, "clean_captures": attempt}
        if not best["diff_pixels"]:
            break
        time.sleep(0.1)
    return best


def _panel_above_target(target_wid: int) -> bool:
    """Independent CGWindowList check: overlay host panel stacked above Target."""
    windows = sample()["windows"]
    order = " > ".join(labelled(windows, {target_wid: "Target"}))
    return "panel > Target" in order


def _panel_absent() -> bool:
    """Independent CGWindowList check: no overlay host panels on screen."""
    return not any(w["owner"] == HOST for w in sample()["windows"])


def _mcp_guidance(desktop: Desktop, **args: Any) -> Payload:
    return desktop.call("desktop_guidance", **args)


def run_guidance() -> None:
    log_path = EVIDENCE / "guidance-menu.log"
    with ExitStack() as stack:
        stack.enter_context(process("guidance-menu", [FIXTURE, "Menu", str(CONTROL)]))
        # Wait for all three Menu fixture windows so Custom cannot appear later
        # and overlap Target's HitCounter mid-test.
        wait_for(
            lambda: sum("created" in e for e in lines(log_path)) == 3,
            "all three OverlayFixture Menu windows",
        )
        target_entry = next(e for e in lines(log_path) if e.get("created") == "Target")
        target_pid = int(target_entry["pid"])
        target_wid = int(target_entry["window"])

        desktop = stack.enter_context(daemon())
        endpoint = Path(desktop.env["SKY_CUA_SERVICE_SOCKET_PATH"])
        desktop.activate(target_wid)
        wait_for(lambda: sample()["front"] == target_pid, "Target window foreground")

        # Trigger one warm-up ScreenCaptureKit capture and let macOS's
        # SSMenuAgent sharing notice finish before any focus or pixel checks.
        warmup = rpc(
            endpoint,
            "appshot_capture",
            request_id="guidance-warmup",
            target={"pid": target_pid, "window_id": str(target_wid)},
            flags={"include_ax_text": False},
        )
        assert warmup["type"] == "appshot_capture", warmup
        let_sharing_notice_pass()
        desktop.activate(target_wid)
        wait_for(lambda: sample()["front"] == target_pid, "Target window foreground after notice")

        snap = sample()
        target_win = next(w for w in snap["windows"] if w["id"] == target_wid)
        tb = target_win["bounds"]
        # HitCounter inside OverlayFixture Menu Target:
        # AppKit NSRect(x: 60, y: 160, width: 120, height: 80) in 600x360 content.
        hit_x = float(tb["X"]) + 120.0
        hit_y = float(tb["Y"]) + float(tb["Height"]) - 200.0
        hit_probe = sample(hit_x, hit_y)
        assert hit_probe["front"] == target_pid and hit_probe["hit"] == target_pid, (
            hit_probe,
            target_pid,
            (hit_x, hit_y),
        )
        mark_rect = {
            "x": hit_x - 55.0,
            "y": hit_y - 35.0,
            "width": 110.0,
            "height": 70.0,
        }

        # 1. Verify capability advertisement (independent of mutation grants).
        health = rpc(endpoint, "health")
        assert health.get("ok") is True, health
        assert "mac.guidance.v1" in set(health.get("capabilities") or ()), health

        # 2. Verify CLI `sky-cua-client mac-guidance open` + MCP `desktop_guidance`.
        cli_open = _cli(
            desktop.env,
            "mac-guidance",
            "open",
            "--context-session-id",
            "qa-cli",
            "--turn-id",
            "open-1",
            "--idle-ttl-ms",
            "60000",
        )
        assert cli_open["type"] == "mac_guidance", cli_open
        cli_res = cli_open["result"]
        assert cli_res["accepted"] is True, cli_res
        assert cli_res["host"]["available"] is True, cli_res
        assert cli_res["host"]["visible_overlay"] is True, cli_res
        assert cli_res["host"]["click_through"] is True, cli_res
        owner_sid = cli_res["session_id"]
        owner_tok = cli_res["caller_token"]
        assert owner_sid and owner_tok, cli_res

        major_ver = int(platform.mac_ver()[0].split(".")[0])
        expected_protection = (
            "window_server_exclusion" if major_ver >= 27 else "service_capture_barrier"
        )
        assert cli_res["capture_protection"] == expected_protection, (
            cli_res["capture_protection"],
            expected_protection,
        )

        # 3. Latency proof: paint & clear cleanly over LATENCY_SAMPLES cycles.
        first_paint_us: list[int] = []
        clear_us: list[int] = []
        hits_before_guidance = sum(1 for e in lines(log_path) if e.get("effect") == "hit")
        events_before_guidance = sum(1 for e in lines(log_path) if "event" in e)

        for idx in range(LATENCY_SAMPLES):
            up = _mcp_guidance(
                desktop,
                operation="upsert",
                session_id=owner_sid,
                caller_token=owner_tok,
                mark={
                    "id": f"lat-{idx}",
                    "target": {"window_id": str(target_wid), "owner_pid": target_pid},
                    "anchor": {"mode": "desktop_logical"},
                    "geometry": {
                        "kind": "rectangle",
                        "bounds": mark_rect,
                        "corner_radius_px": 8.0,
                    },
                    "tone": "guide",
                    "ttl_ms": 15000,
                },
                wait_ms=1500,
            )
            assert up["accepted"] is True, up
            assert up["timing"]["presented"] is True, up
            assert up["marks"] and up["marks"][0]["visible"] is True, up
            assert up["marks"][0]["authority"] == "guide_only", up
            fp = up["timing"]["first_paint_us"]
            assert isinstance(fp, int) and fp > 0, up["timing"]
            first_paint_us.append(fp)

            clr = _mcp_guidance(
                desktop,
                operation="clear_all",
                session_id=owner_sid,
                caller_token=owner_tok,
                wait_ms=1500,
            )
            assert clr["accepted"] is True, clr
            assert clr["timing"]["presented"] is True, clr
            assert clr["marks"] == [], clr
            cu = clr["timing"]["clear_us"]
            assert isinstance(cu, int) and cu > 0, clr["timing"]
            clear_us.append(cu)
        wait_for(_panel_absent, "overlay panel absent after latency clear")

        # 4. Paint a persistent composite (rectangle + arrow + label) over Target's
        # HitCounter and verify:
        #   a) zero focus steal, zero spurious fixture input, CGWindowList panel witness
        #   b) foreign session cannot mutate/clear/read owner's marks
        #   c) tightly bracketed #132 capture exclusion (active -> clear -> clean)
        #   d) click-through while CGWindowList confirms panel is visibly above Target
        mark_json = json.dumps(
            {
                "id": "guide-box",
                "target": {"window_id": str(target_wid), "owner_pid": target_pid},
                "anchor": {"mode": "desktop_logical"},
                "geometry": {
                    "kind": "rectangle",
                    "bounds": mark_rect,
                    "corner_radius_px": 8.0,
                },
                "tone": "guide",
                "ttl_ms": 20000,
            }
        )
        cli_up = _cli(
            desktop.env,
            "mac-guidance",
            "upsert",
            "--context-session-id",
            "qa-cli",
            "--turn-id",
            "upsert-box",
            "--session-id",
            owner_sid,
            "--caller-token",
            owner_tok,
            "--mark-json",
            mark_json,
            "--wait-ms",
            "1500",
        )["result"]
        assert cli_up["accepted"] is True and cli_up["timing"]["presented"] is True, cli_up
        assert cli_up["marks"][0]["visible"] is True, cli_up

        arrow_up = _mcp_guidance(
            desktop,
            operation="upsert",
            session_id=owner_sid,
            caller_token=owner_tok,
            mark={
                "id": "guide-arrow",
                "target": {"window_id": str(target_wid), "owner_pid": target_pid},
                "anchor": {"mode": "desktop_logical"},
                "geometry": {
                    "kind": "arrow",
                    "from": {"x": mark_rect["x"] - 40.0, "y": mark_rect["y"] - 20.0},
                    "to": {"x": mark_rect["x"] + 6.0, "y": mark_rect["y"] + 6.0},
                },
                "tone": "guide",
                "ttl_ms": 20000,
            },
            wait_ms=1500,
        )
        assert arrow_up["accepted"] is True and arrow_up["timing"]["presented"] is True, arrow_up

        lbl_up = _mcp_guidance(
            desktop,
            operation="upsert",
            session_id=owner_sid,
            caller_token=owner_tok,
            mark={
                "id": "guide-label",
                "target": {"window_id": str(target_wid), "owner_pid": target_pid},
                "anchor": {"mode": "desktop_logical"},
                "geometry": {
                    "kind": "label",
                    "position": {"x": mark_rect["x"] + 8.0, "y": mark_rect["y"] + 16.0},
                    "text": "Click target",
                },
                "tone": "guide",
                "ttl_ms": 20000,
            },
            wait_ms=1500,
        )
        assert lbl_up["accepted"] is True and lbl_up["timing"]["presented"] is True, lbl_up
        assert len(lbl_up["marks"]) == 3 and all(m["visible"] for m in lbl_up["marks"]), lbl_up

        # Independent CGWindowList witness: overlay panel is visibly stacked above Target.
        wait_for(
            lambda: _panel_above_target(target_wid),
            "CGWindowList overlay panel stacked above Target",
        )

        # Confirm zero focus steal and zero spurious input during guidance painting.
        assert sample()["front"] == target_pid, "guidance stole foreground focus"
        assert sum(1 for e in lines(log_path) if e.get("effect") == "hit") == hits_before_guidance
        assert sum(1 for e in lines(log_path) if "event" in e) == events_before_guidance

        # 4b. Foreign caller isolation.
        foreign = _mcp_guidance(desktop, operation="open", idle_ttl_ms=60000)
        foreign_sid = foreign["session_id"]
        foreign_tok = foreign["caller_token"]
        assert foreign_sid != owner_sid

        for bad_action in (
            {
                "op": "remove",
                "session_id": owner_sid,
                "caller_token": foreign_tok,
                "mark_id": "guide-box",
            },
            {
                "op": "clear_all",
                "session_id": owner_sid,
                "caller_token": foreign_tok,
            },
            {
                "op": "status",
                "session_id": owner_sid,
                "caller_token": foreign_tok,
            },
        ):
            refused = rpc(
                endpoint,
                "mac_guidance",
                context={"session_id": "qa-foreign", "turn_id": f"refuse-{bad_action['op']}"},
                action=bad_action,
            )
            assert refused["type"] == "error" and refused["code"] == "SKY_CUA_GUIDANCE_NOT_OWNER", (
                refused
            )

        # Foreign session's own clear_all must leave owner's 3 marks untouched.
        foreign_clear = _mcp_guidance(
            desktop,
            operation="clear_all",
            session_id=foreign_sid,
            caller_token=foreign_tok,
        )
        assert foreign_clear["marks"] == [] and foreign_clear["host"]["active_mark_count"] == 3, (
            foreign_clear
        )
        _mcp_guidance(desktop, operation="close", session_id=foreign_sid, caller_token=foreign_tok)

        # 4c. Tightly bracketed #132 capture exclusion (zero clicks or focus
        # changes between the active and clean capture pairs).
        assert _panel_above_target(target_wid), "panel must remain stacked above Target"
        win_active = rpc(
            endpoint,
            "appshot_capture",
            request_id="guidance-win-active",
            target={"pid": target_pid, "window_id": str(target_wid)},
            flags={"include_ax_text": False},
        )
        assert win_active["type"] == "appshot_capture", win_active
        win_active_path = Path(win_active["result"]["image"]["path"])

        disp_active = rpc(endpoint, "screenshot")
        assert disp_active["type"] == "screenshot", disp_active
        disp_capture = disp_active["snapshot"]["capture"]
        disp_active_path = Path(disp_capture["inspection_image_path"])
        disp_rect = disp_capture.get("source_logical_rect") or disp_capture["logical_rect"]

        # Wait for capture-barrier restore before clearing so we also verify
        # restore works on macOS < 27, then clear and capture clean baselines.
        wait_for(
            lambda: _panel_above_target(target_wid),
            "overlay panel restored above Target after capture",
        )
        cleared_for_baseline = _mcp_guidance(
            desktop,
            operation="clear_all",
            session_id=owner_sid,
            caller_token=owner_tok,
            wait_ms=1500,
        )
        assert cleared_for_baseline["accepted"] is True, cleared_for_baseline
        assert cleared_for_baseline["marks"] == [], cleared_for_baseline
        wait_for(_panel_absent, "overlay panel absent before clean baseline captures")

        win_diff = _matching_clean_window(endpoint, target_pid, target_wid, win_active_path)

        disp_clean = rpc(endpoint, "screenshot")
        assert disp_clean["type"] == "screenshot", disp_clean
        disp_clean_path = Path(disp_clean["snapshot"]["capture"]["inspection_image_path"])

        # 4d. Re-paint mark over HitCounter, wait for independent CGWindowList
        # witness proving the panel is visibly above Target, then click through it.
        repaint = _mcp_guidance(
            desktop,
            operation="upsert",
            session_id=owner_sid,
            caller_token=owner_tok,
            mark={
                "id": "click-through-box",
                "target": {"window_id": str(target_wid), "owner_pid": target_pid},
                "anchor": {"mode": "desktop_logical"},
                "geometry": {
                    "kind": "rectangle",
                    "bounds": mark_rect,
                    "corner_radius_px": 8.0,
                },
                "tone": "guide",
                "ttl_ms": 20000,
            },
            wait_ms=1500,
        )
        assert repaint["accepted"] is True and repaint["timing"]["presented"] is True, repaint
        wait_for(
            lambda: _panel_above_target(target_wid),
            "CGWindowList overlay panel visible above Target before click-through",
        )
        with held("mouse", hit_x, hit_y):
            time.sleep(0.08)
        wait_for(
            lambda: (
                sum(1 for e in lines(log_path) if e.get("effect") == "hit")
                == hits_before_guidance + 1
            ),
            "deliberate click through guidance mark reached Target HitCounter",
        )
        assert sample()["front"] == target_pid, "Target remained foreground after click-through"

        # 5. Pending-decision feedback mark + resolution.
        pending = _mcp_guidance(
            desktop,
            operation="pending_decision",
            session_id=owner_sid,
            caller_token=owner_tok,
            mark_id="approve-box",
            decision_id="dec-qa-1",
            bounds=mark_rect,
            target={"window_id": str(target_wid), "owner_pid": target_pid},
            action_hint="Approve action",
            ttl_ms=15000,
            wait_ms=1500,
        )
        assert pending["accepted"] is True and pending["timing"]["presented"] is True, pending
        pending_mark = next(m for m in pending["marks"] if m["id"] == "approve-box")
        assert pending_mark["authority"] == "pending_decision_feedback_only", pending_mark
        assert pending_mark["visible"] is True, pending_mark
        assert (
            sum(1 for e in lines(log_path) if e.get("effect") == "hit") == hits_before_guidance + 1
        ), "pending_decision must never emit input"

        resolved = _mcp_guidance(
            desktop,
            operation="resolve_decision",
            session_id=owner_sid,
            caller_token=owner_tok,
            decision_id="dec-qa-1",
            outcome="refused",
            wait_ms=1500,
        )
        assert resolved["accepted"] is True, resolved
        assert all(m["id"] != "approve-box" for m in resolved["marks"]), resolved

        # Close session, verify CGWindowList panel absent, and verify closed
        # session token is rejected with SKY_CUA_GUIDANCE_UNKNOWN_SESSION.
        closed = _mcp_guidance(
            desktop,
            operation="close",
            session_id=owner_sid,
            caller_token=owner_tok,
            wait_ms=1500,
        )
        assert closed["accepted"] is True and closed["timing"]["presented"] is True, closed
        assert closed["marks"] == [] and closed["host"]["active_mark_count"] == 0, closed
        wait_for(_panel_absent, "overlay panel absent after session close")

        after_close = rpc(
            endpoint,
            "mac_guidance",
            context={"session_id": "qa-after-close", "turn_id": "status-after-close"},
            action={"op": "status", "session_id": owner_sid, "caller_token": owner_tok},
        )
        assert (
            after_close["type"] == "error"
            and after_close["code"] == "SKY_CUA_GUIDANCE_UNKNOWN_SESSION"
        ), after_close

        # Crop the exact marked region in normalized display coordinates.
        dw = float(disp_rect["width"])
        dh = float(disp_rect["height"])
        dx0 = (mark_rect["x"] - float(disp_rect["x"])) / dw
        dy0 = (mark_rect["y"] - float(disp_rect["y"])) / dh
        dx1 = (mark_rect["x"] + mark_rect["width"] - float(disp_rect["x"])) / dw
        dy1 = (mark_rect["y"] + mark_rect["height"] - float(disp_rect["y"])) / dh
        disp_diff = _region_diff(
            disp_active_path,
            disp_clean_path,
            "guidance-display",
            crop_norm=(dx0, dy0, dx1, dy1),
        )

        report = {
            "macos_version": platform.mac_ver()[0],
            "capture_protection": cli_res["capture_protection"],
            "latency_samples": LATENCY_SAMPLES,
            "first_paint_ms": {
                "p50": _percentile_ms(first_paint_us, 50),
                "p95": _percentile_ms(first_paint_us, 95),
                "samples_us": first_paint_us,
            },
            "clear_ms": {
                "p50": _percentile_ms(clear_us, 50),
                "p95": _percentile_ms(clear_us, 95),
                "samples_us": clear_us,
            },
            "cgwindowlist_panel_witness": True,
            "click_through_hits": 1,
            "focus_stolen": False,
            "foreign_caller_refused": True,
            "pending_decision_resolved": True,
            "post_close_unknown_session": True,
            "window_capture_exclusion": win_diff,
            "display_capture_exclusion": disp_diff,
            "scope_note": (
                "Verified overlay-host presentation, CGWindowList panel stacking, "
                "and window + whole-display model capture exclusion inside the Sky Box "
                "guest; external host-display scanout recording was not run in this check."
            ),
        }
        save("guidance-functional", report)
        print(json.dumps(report), flush=True)

        assert win_diff["diff_pixels"] == 0, report
        assert disp_diff["diff_pixels"] == 0, report
