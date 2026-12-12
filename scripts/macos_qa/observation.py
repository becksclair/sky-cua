"""A partial AX walk must still locate a control on the downscaled model image."""

from __future__ import annotations

import base64
import re
import subprocess

from live_desktop_smoke import appshot_action_fences, grouped_structured_result
from macos_qa.delivery import REQUESTS, daemon, save, window_state
from macos_qa.probes import CONTROL, EVIDENCE, bring_forward, fixture, sample, wait_for


def observation() -> None:
    with daemon(model_width=306) as desktop, fixture("Observation") as pid:
        bring_forward("Observation", pid)
        window = desktop.window(pid, "Observation 0")
        (CONTROL / "observation-armed").touch()
        response = desktop.client.tools_call(
            next(REQUESTS), "observe", {"surface": "desktop", "window_id": str(window)}
        )
        save("observation", response)
        assert not response.get("isError")
        shot = grouped_structured_result(response)
        assert int(shot["window_id"]) == window
        assert (CONTROL / "observation-waiting").exists() and not (
            CONTROL / "observation-answered"
        ).exists()
        codes = {entry["code"] for entry in shot["diagnostics"]}
        assert "AccessibilityTreeTimedOut" in codes and "AccessibilityTreeTruncated" not in codes
        assert shot["accessibility"] == "available" and not shot["coverage"]["semantics_complete"]
        assert any("Count Observation" in block.get("text", "") for block in response["content"])
        # AppKit can expose the control as AXUnknown during the interrupted walk.
        [button] = [e for e in shot["elements"] if e.get("name") == "Count Observation"]
        assert button["bounds"]["space"] == "stream_pixels"
        point, pixels = desktop.point(shot, button)
        image = EVIDENCE / shot["image"]["filename"]
        [inline] = [block for block in response["content"] if block["type"] == "image"]
        assert base64.b64decode(inline["data"]) == image.read_bytes()
        info = subprocess.check_output(["sips", "-g", "pixelWidth", image], text=True)
        assert re.search(r"pixelWidth: 306\b", info) and shot["bounds"]["width"] == 510
        # AppKit is bottom-up. The button center is (396, 250) in the content view.
        assert abs(pixels["x"] - 396 * 0.6) < 2
        assert abs(pixels["y"] - (shot["bounds"]["height"] - 250) * 0.6) < 2
        wait_for((CONTROL / "observation-answered").exists, "delayed getter to return")
        before = sample(*point)
        save("observation-before", before)
        assert before["hit"] == pid and window_state(before, window)["title"] == "Observation 0"
        desktop.call(
            "desktop_pointer",
            operation="click",
            **appshot_action_fences(shot),
            x=pixels["x"],
            y=pixels["y"],
        )
        wait_for(lambda: window_state(sample(), window)["title"] == "Observation 1", "counter", 3)
        after = desktop.observe(window)
        assert after["title"] == "Observation 1" and after["coverage"]["semantics_complete"]
