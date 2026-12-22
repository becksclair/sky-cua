"""Desktop MCP delivery checks with independent AppKit and window-server evidence."""

from __future__ import annotations

import hashlib
import itertools
import json
import os
import plistlib
import re
import shutil
import subprocess
import tempfile
import time
from collections.abc import Callable, Iterator
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing, contextmanager
from pathlib import Path
from typing import Any

from _mcp_stdio import McpClient
from live_desktop_smoke import appshot_action_fences, grouped_structured_result
from macos_qa.probes import (
    BUILD,
    CONTROL,
    EVIDENCE,
    Results,
    bring_forward,
    fixture,
    process,
    sample,
    wait_for,
)

Payload = dict[str, Any]
REQUESTS = itertools.count(10)


def save(label: str, data: Any) -> None:
    (EVIDENCE / f"{label}.json").write_text(json.dumps(data, indent=2))


def daemon_log() -> str:
    return re.sub(r"\x1b\[[0-9;]*m", "", (EVIDENCE / "daemon.log").read_text())


class ToolFailure(RuntimeError):
    """A refused tool call, with everything that the caller was told."""

    def __init__(self, tool: str, result: Payload):
        super().__init__(f"{tool} failed: {result.get('code')} {result.get('diagnostics')}")
        self.result = result


class Desktop:
    def __init__(self, client: McpClient, env: dict[str, str]):
        self.client = client
        self.env = env
        self.runtime = Path(env["XDG_RUNTIME_DIR"])
        client.initialize()
        assert {"doctor", "observe", "list_resources", "desktop_pointer"} <= {
            tool["name"] for tool in client.tools_list()
        }
        self.call("doctor")

    def call(self, tool: str, *, expected_error: str | None = None, **args: Any) -> Payload:
        number = next(REQUESTS)
        response = self.client.tools_call(number, tool, args)
        result = grouped_structured_result(response)
        save(f"{number}-{tool}", {"args": args, "result": result, "error": response.get("isError")})
        if response.get("isError"):
            if not expected_error or result.get("code") != expected_error:
                raise ToolFailure(tool, result)
        else:
            assert not expected_error, f"{tool} should have refused with {expected_error}"
        return result

    def health(self) -> None:
        reply = json.loads(
            subprocess.check_output(
                [BUILD / "sky-cua-client", "health"],
                env=self.env,
                cwd=self.runtime.parent,
                timeout=3,
            )
        )
        save("health", reply)
        assert reply["ok"] and reply["service_socket"] == self.env["SKY_CUA_SERVICE_SOCKET_PATH"]

    def window(self, pid: int, title: str) -> int:
        listing = self.call("list_resources", surface="desktop", resource="windows")
        candidates = [
            w for w in listing["windows"] if w["pid"] == pid and title in (w.get("title") or "")
        ]
        assert len(candidates) == 1, (pid, title, candidates)
        return int(candidates[0]["window_id"])

    def observe(self, window: int) -> Payload:
        shot = self.call("observe", surface="desktop", window_id=str(window), element_limit=1500)
        assert int(shot["window_id"]) == window and shot["surface"] == "desktop"
        return shot

    def activate(self, window: int) -> None:
        """Raise a window that was just created. CoreGraphics can list it first."""
        deadline = time.monotonic() + 5
        while True:
            try:
                self.call("activate_window", window_id=str(window))
                return
            except ToolFailure as error:
                outcome = error.result.get("outcome") or {}
                missing = outcome.get("code") == "AccessibilityCoverageLimited"
                if not missing or time.monotonic() > deadline:
                    raise
            time.sleep(0.1)

    def point(
        self, shot: Payload, element: Payload, *, offset: tuple[float, float] = (0.5, 0.5)
    ) -> tuple[tuple[float, float], dict[str, float]]:
        # Use the actual model dimensions, which may differ from backing pixels.
        image = shot["image"]
        source = self.runtime / "sky-cua/appshots" / image["filename"]
        assert hashlib.sha256(source.read_bytes()).hexdigest() == image["sha256"]
        shutil.copyfile(source, EVIDENCE / source.name)
        info = subprocess.check_output(
            ["sips", "-g", "pixelWidth", "-g", "pixelHeight", source], text=True
        )
        width, height = map(int, re.findall(r"pixel(?:Width|Height): (\d+)", info))
        return coordinates(shot["bounds"], element["bounds"], width, height, offset=offset)


def coordinates(
    frame: Payload,
    rect: Payload,
    width: int,
    height: int,
    *,
    offset: tuple[float, float] = (0.5, 0.5),
) -> tuple[tuple[float, float], dict[str, float]]:
    assert frame["space"] == "desktop_logical" and rect["width"] > 0 and rect["height"] > 0
    x = rect["x"] + rect["width"] * offset[0]
    y = rect["y"] + rect["height"] * offset[1]
    if rect["space"] == "desktop_logical":
        sx, sy = (
            (x - frame["x"]) * width / frame["width"],
            (y - frame["y"]) * height / frame["height"],
        )
    elif rect["space"] == "stream_pixels":
        sx, sy = x, y
        x, y = frame["x"] + sx * frame["width"] / width, frame["y"] + sy * frame["height"] / height
    else:
        raise ValueError(f"Unknown AX coordinate space {rect['space']}")
    assert 0 <= sx < width and 0 <= sy < height, (rect, frame)
    return (x, y), {"x": sx, "y": sy}


def control(shot: Payload, role: str, name: str) -> Payload:
    matches = [
        e
        for e in shot["elements"]
        if e["role"] == role and e.get("name") == name and e.get("bounds")
    ]
    assert len(matches) == 1, f"Expected one {role} named {name}, saw {len(matches)}"
    return matches[0]


@contextmanager
def daemon(*, model_width: int | None = None) -> Iterator[Desktop]:
    # Own the service process and its socket. A second client tests concurrency
    # without using the first client's serial stdin or starting another service.
    with ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory(dir="/tmp")))
        env = {k: v for k, v in os.environ.items() if not k.startswith(("SKY_CUA_", "XDG_"))}
        for key in (
            "HOME",
            "XDG_RUNTIME_DIR",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "TMPDIR",
        ):
            path = root / key
            path.mkdir(mode=0o700)
            env[key] = str(path)
        socket = root / "service.sock"
        service = str(BUILD / "sky-cua-service")
        env.update(
            SKY_CUA_SERVICE_PATH=service,
            SKY_CUA_SERVICE_SOCKET_PATH=str(socket),
            SKY_CUA_OVERLAY_HOST_PATH=str(BUILD / "sky-cua-overlay-host"),
            SKY_CUA_PHONE_DIRECT="0",
            RUST_LOG="info,sky_cua_ax=debug",
        )
        if model_width is not None:
            env["SKY_CUA_MODEL_SCREENSHOT_MAX_WIDTH"] = str(model_width)
            env["SKY_CUA_MODEL_SUPPORTS_IMAGES"] = "true"
        stack.enter_context(process("daemon", [service, "daemon"], env=env, cwd=root))
        wait_for(socket.is_socket, "private daemon socket")
        identity = socket.stat().st_ino

        client = McpClient([str(BUILD / "sky-cua-client"), "mcp"], base_env=env, cwd=root)
        yield Desktop(stack.enter_context(closing(client)), env)
        assert socket.stat().st_ino == identity, "daemon was replaced during the check"


def slow_read(desktop: Desktop, target: int) -> None:
    fast_id = desktop.window(target, "Target 0")
    with fixture("Slow") as slow, ThreadPoolExecutor(max_workers=1) as pool:
        slow_id = desktop.window(slow, "Slow 0")
        (CONTROL / "armed").touch()
        started = time.monotonic()
        task = pool.submit(desktop.observe, slow_id)
        wait_for(lambda: task.done() or (CONTROL / "waiting").exists(), "slow AX request")
        assert (CONTROL / "waiting").exists() and not task.done(), "slow getter was never entered"
        # Desktop observations are deliberately serialized. Health has a separate
        # service connection and must finish during the slow observation itself.
        health_start = time.monotonic()
        desktop.health()
        health_s = time.monotonic() - health_start
        in_flight = not task.done()
        partial = task.result()
        elapsed = time.monotonic() - started
        fast = desktop.observe(fast_id)
        save(
            "slow",
            {
                "health_s": health_s,
                "slow_s": elapsed,
                "overlap": in_flight,
                "recovered_s": time.monotonic() - started,
            },
        )
        control(fast, "button", "Count Target")
        assert in_flight and elapsed < 4 and not (CONTROL / "answered").exists()
        assert not partial["coverage"]["semantics_complete"]
        assert any(
            d["code"] == "AccessibilityTreeTimedOut" and "deadline" in d["message"]
            for d in partial["diagnostics"]
        ), partial["diagnostics"]
        log = daemon_log()
        for pid, window in ((slow, slow_id), (target, fast_id)):
            assert f'pid={pid} window_id={window} worker="sky-cua-ax-{pid}"' in log, (
                f"no worker-lane evidence for window {window} of pid {pid}"
            )


def window_state(state: Payload, window: int) -> Payload:
    return next(w for w in state["windows"] if w["id"] == window)


def native_click(desktop: Desktop, target: int, cover: int, label: str) -> None:
    if label != "focused":
        bring_forward("Cover", cover, "float" if label == "floating" else "normal")
    window = desktop.window(target, "Target ")
    sibling = desktop.window(target, "Sibling 0")
    shot = desktop.observe(window)
    button = control(shot, "button", "Count Target")
    if label != "normal":
        # Pick an interior point away from the previous successful HID click.
        rect = button["bounds"]
        button = {**button, "bounds": {**rect, "width": rect["width"] / 2}}
    point, pixels = desktop.point(shot, button)
    before = sample(*point)
    save(label + "-before", before)
    assert before["front"] == (target if label == "focused" else cover)
    assert before["hit"] == cover
    if label != "normal":
        assert list(point) != before["pointer"]
    count = int(window_state(before, window)["title"].split()[-1])
    try:
        # Native secondary clicks still require the activation/HID path.
        result = desktop.call(
            "desktop_pointer",
            operation="secondary_click",
            **appshot_action_fences(shot),
            **pixels,
            expected_error="ActionRequiresPhysicalInput" if label != "normal" else None,
        )
    finally:
        time.sleep(0.45)
        after = sample(*point)
        save(label + "-after", after)
        assert window_state(before, sibling) == window_state(after, sibling)
        assert '"down"' not in (EVIDENCE / "Cover.log").read_text(), "cover received a mouse down"
    assert after["front"] == target
    assert [w for w in before["windows"] if w["pid"] == cover] == [
        w for w in after["windows"] if w["pid"] == cover
    ]
    if label != "normal":
        assert f"pointer would miss macOS window {window}" in result["diagnostics"][0]["message"]
        assert after["hit"] == cover
        assert before["pointer"] == after["pointer"]
        assert window_state(after, window) == window_state(before, window)
        return
    assert after["hit"] == target
    assert window_state(after, window)["title"] == f"Target {count + 1}"
    assert "ProcessTargetedInputUnavailable" in {d["code"] for d in result["diagnostics"]}


def run_delivery(report: Results, suite: str, target: int, missing: set[str]) -> None:
    if missing:
        report.record(suite + "_delivery", "BLOCKED " + ", ".join(sorted(missing)))
        return
    with daemon() as desktop:
        if suite in ("native", "all"):
            report.check("slow_ax", lambda: slow_read(desktop, target))
            from macos_qa.gestures import covered_key

            with fixture("Cover") as cover:
                report.check("obscured", lambda: native_click(desktop, target, cover, "normal"))
                report.check("background_key", lambda: covered_key(desktop, target, cover))
                report.check("floating", lambda: native_click(desktop, target, cover, "floating"))
                report.check("focused", lambda: native_click(desktop, target, cover, "focused"))
        for engine, runtime in (("chromium", "Chromium.tar"), ("electron", "Electron.zip")):
            if suite in ("all", "engines", engine):
                report.check(
                    engine,
                    lambda engine=engine: engine_checks(report, desktop, engine),
                    "" if (BUILD / runtime).is_file() else f"missing {runtime}",
                )


@contextmanager
def engine_app(
    engine: str,
    page_name: str = "page.html",
    loaded: Callable[[set[str]], bool] | None = None,
) -> Iterator[int]:
    directory = CONTROL / engine
    directory.mkdir()
    flags = [
        f"--user-data-dir={directory}/profile",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-background-networking",
        "--disable-component-update",
        "--disable-sync",
    ]
    page = Path(__file__).with_name(page_name).as_uri()
    if engine == "chromium":
        subprocess.run(["tar", "-xf", BUILD / "Chromium.tar", "-C", directory], check=True)
        (app,) = directory.glob("*.app")

        metadata = plistlib.loads((app / "Contents/Info.plist").read_bytes())
        command = [
            str(app / "Contents/MacOS" / metadata["CFBundleExecutable"]),
            *flags,
            "--disable-popup-blocking",
            "--window-size=850,560",
        ]
        launch = [*command, "--window-position=80,100", page + "?label=SkyTarget&popup=1"]
    else:
        subprocess.run(["ditto", "-x", "-k", BUILD / "Electron.zip", directory], check=True)
        metadata = plistlib.loads((directory / "Electron.app/Contents/Info.plist").read_bytes())
        launch = [
            str(directory / "Electron.app/Contents/MacOS/Electron"),
            *flags,
            str(Path(__file__).with_name("electron.cjs")),
        ]

    save(
        engine + "-version",
        {k: metadata[k] for k in ("CFBundleIdentifier", "CFBundleShortVersionString")},
    )
    env = {**os.environ, "SKY_QA_PAGE": page_name}
    ready = {"SkyTarget clicks=0 backs=0", "SkySibling clicks=0 backs=0"}
    if page_name != "page.html":
        ready = {"SkyTarget page=0 inner=0", "SkySibling page=0 inner=0"}
    with process(engine, launch, env=env) as pid:

        def visible() -> bool:
            # A Chromium window can have its final title while still transparent.
            titles = {
                w["title"]
                for w in sample()["windows"]
                if w["pid"] == pid and w["layer"] == 0 and w["alpha"] == 1
            }
            return loaded(titles) if loaded else ready <= titles

        wait_for(visible, "both fixture windows must finish appearing", 25)
        save(engine + "-ready", sample())
        yield pid


def verify_click(
    before: Payload,
    after: Payload,
    target: int,
    sibling: int,
    cover: int,
    previous: str,
    expected: str,
) -> None:
    original = window_state(before, target)
    actual = window_state(after, target)
    assert original["pid"] == window_state(before, sibling)["pid"] != cover
    assert before["front"] == after["front"] == before["hit"] == after["hit"] == cover
    assert before["pointer"] == after["pointer"]
    assert original["title"] == previous and previous != expected
    assert actual == {**original, "title": expected}, (actual, expected)
    assert window_state(before, sibling) == window_state(after, sibling)
    assert [w for w in before["windows"] if w["pid"] == cover] == [
        w for w in after["windows"] if w["pid"] == cover
    ]

    assert fixture_order(before, cover, sibling, target) == fixture_order(
        after, cover, sibling, target
    )


def fixture_order(state: Payload, cover: int, sibling: int, target: int) -> list[int]:
    pid = window_state(state, target)["pid"]
    stack = [w["id"] for w in state["windows"] if w["pid"] in (cover, pid) and w["layer"] == 0]
    assert window_state(state, stack[0])["pid"] == cover, stack
    assert stack.index(sibling) < stack.index(target), stack
    return stack


def verify_trace(
    trace: list[Payload],
    stack: list[int],
    pointer: list[float],
    *,
    returned: float,
    settling: float,
) -> None:
    assert trace and trace[0]["time"] <= returned, "missing samples inside the MCP call"
    assert trace[-1]["time"] > settling, "missing samples while the window stack settled"
    for tick in trace:
        assert tick["active"] and tick["order"] == stack and tick["pointer"] == pointer, tick


def engine_button(shot: Payload, engine: str, native: bool) -> Payload:
    if not native:
        return control(shot, "button", "Increment fixture")
    if engine == "chromium":
        return control(shot, "button", "Back")
    # AppKit traffic lights have a subrole but no accessible name.
    matches = [
        e
        for e in shot["elements"]
        if e["role"] == "button"
        and e.get("bounds")
        and "subrole=AXCloseButton" in (e.get("description") or "").split()
    ]
    assert len(matches) == 1, f"Expected a single close button, got {len(matches)}"
    return matches[0]


def check_wake(report: Results, desktop: Desktop, engine: str, pid: int, window: int) -> None:
    shot = desktop.observe(window)
    activation = [
        line
        for line in daemon_log().splitlines()
        if "re-read Chromium accessibility tree" in line and f"pid={pid} " in line
    ]
    save(f"{engine}-activation", activation)
    first = engine_button(shot, engine, False)
    assert first["bounds"]["width"] > 0 and first["bounds"]["height"] > 0
    if not activation:
        report.record(engine + "_wake", "BLOCKED first observation had an active tree")
    else:
        assert len(activation) == 1
        stats = dict(re.findall(r"(\w+)=(\d+)", activation[0]))
        assert int(stats["web_areas"]) == 0 or int(stats["empty_web_areas"]) > 0
        assert int(stats["web_areas_after"]) > 0
        assert int(stats["web_elements_after"]) > int(stats["web_elements"])
        report.record(engine + "_wake", "PASS")
    # Renderer actions can arrive later than the role and bounds. Refresh
    # only the observation. Never retry a click to learn whether it landed.
    if "click" not in first["semantic_actions"]:
        time.sleep(2.4)
        last = engine_button(desktop.observe(window), engine, False)
        assert "click" in last["semantic_actions"], last


def engine_checks(report: Results, desktop: Desktop, engine: str) -> None:
    with engine_app(engine) as pid, fixture("Cover", "partial", str(pid), "gestures") as cover:
        bring_forward("Cover", cover)
        window = desktop.window(pid, "SkyTarget clicks=0 backs=0")
        sibling = desktop.window(pid, "SkySibling clicks=0 backs=0")
        check_wake(report, desktop, engine, pid, window)
        # Keep a strip visible while the renderer initializes, then obscure
        # the entire target for both routes. Confirm the overlap on every click.
        bring_forward("Cover", cover, "full")
        previous = "SkyTarget clicks=0 backs=0"
        # Exercise the first raw click before any AX press. The canvas has
        # no click action and records the actual mouse sequence and local point.
        for route, kind, change in (
            ("pixel", "surface", "mousedown1,mouseup1,click1 at 168,18"),
            ("pixel", "content", "clicks=1 backs=0"),
            ("pixel", "native", "clicks=1 backs=1" if engine == "chromium" else "closes=1"),
            (
                "element",
                "content",
                "clicks=2 backs=1" if engine == "chromium" else "clicks=2 backs=0",
            ),
            ("element", "native", "clicks=2 backs=2" if engine == "chromium" else "closes=2"),
        ):
            label = f"{engine}-{route}-{kind}"
            expected = "SkyTarget " + change
            shot = desktop.observe(window)
            if kind == "surface":
                button = control(shot, "image", "Coordinate surface")
                assert "click" not in button["semantic_actions"], button
                point, pixels = desktop.point(shot, button, offset=(0.75, 0.25))
            else:
                button = engine_button(shot, engine, kind == "native")
                point, pixels = desktop.point(shot, button)
            if route == "element":
                assert "click" in button["semantic_actions"], button
                args: Payload = {"element_index": button["element_index"]}
            else:
                args = pixels

            before = sample(*point)
            save(label + "-before", before)
            stack = fixture_order(before, cover, sibling, window)
            assert before["front"] == before["hit"] == cover
            assert window_state(before, window)["title"] == previous
            covering = next(w for w in before["windows"] if w["pid"] == cover and w["layer"] == 0)
            bounds = window_state(before, window)["bounds"]
            peer = window_state(before, sibling)["bounds"]
            for axis, edge, coordinate in (("X", "Width", point[0]), ("Y", "Height", point[1])):
                origin = covering["bounds"][axis]
                assert (
                    origin <= bounds[axis]
                    and origin + covering["bounds"][edge] >= bounds[axis] + bounds[edge]
                )
                if kind in ("content", "surface"):
                    assert peer[axis] <= coordinate < peer[axis] + peer[edge], (
                        "missing sibling overlap"
                    )

            start = time.time()
            try:
                result = desktop.call(
                    "desktop_pointer", operation="click", **appshot_action_fences(shot), **args
                )
            finally:
                returned = time.time()
                # The window server can publish a title after the action
                # returns. Observe until it changes, never repeat the action.
                deadline = time.monotonic() + 3
                while time.monotonic() < deadline:
                    if window_state(sample(), window)["title"] != previous:
                        break
                    time.sleep(0.08)
                settling = time.time()
                time.sleep(0.4)
                after = sample(*point)
                save(label + "-after", after)
            codes = {entry["code"] for entry in result["diagnostics"]}
            log = (EVIDENCE / "Cover.log").read_text()
            assert '"down"' not in log
            trace = [json.loads(line) for line in log.splitlines() if '"order"' in line]
            during = [tick for tick in trace if tick["time"] >= start]
            save(label + "-during", during)
            verify_trace(during, stack, before["pointer"], returned=returned, settling=settling)
            assert "ProcessTargetedInputUnavailable" not in codes, "foreground fallback"
            assert ("ProcessTargetedInput" in codes) == (route == "pixel"), result["message"]
            assert "WindowOrderChanged" not in codes, result["diagnostics"]
            if route == "element":
                assert "Accessibility" in result["message"]
            verify_click(before, after, window, sibling, cover, previous, expected)
            report.record(label, "BACKGROUND")
            previous = expected

        from macos_qa.gestures import covered_gestures

        covered_gestures(report, desktop, engine, window, sibling, cover)
