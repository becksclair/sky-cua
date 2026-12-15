"""Read the cursor exclusion stage from captures and from the VM's own display.

A capture cannot witness a window that captures leave out. The hypervisor's
framebuffer can: it holds what the guest display presents. Run this on the
host during `sky-box test -- exclusion`, with a guest whose display is served
by `tart run --vnc-experimental`:

    python3 scripts/macos_qa/scanout.py record <file holding the vnc:// URL> scanout.jsonl
    python3 scripts/macos_qa/scanout.py verify <evidence>/exclusion.json scanout.jsonl

Only measurements are written. The frames are never stored.
"""

from __future__ import annotations

import ctypes
import json
import re
import signal
import socket
import struct
import sys
import time
from collections.abc import Iterator
from contextlib import closing
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

Row = dict[str, Any]

# Display points. ExclusionFixture.swift draws the stage with the same numbers.
DISPLAY = (1440, 900)
REGION = (0, 450, 480, 140)
CURSOR = (140, 520)
GLYPH = (90, 470, 100, 100)
GLOW = (0, 460, 30, 120)
PLAIN = (225, 500, 30, 40)
TICKS = (280, 480)
CELL = 24
TICK_S = 0.05
DESKTOP_SIZE = -223  # RFB pseudo-encoding

# A glyph pixel differs strongly from the flat stage. The glow is a soft pink
# wash, so it is measured as the mean shift from green towards red.
STRONG = 48
GLYPH_PIXELS = 150
GLOW_SHIFT = 12.0
# The most that lossy encoding may move a clean region.
CLEAN_PEAK = 12
CLEAN_SHIFT = 1.5
# Captures of each kind in a series.
REPEATS = 5


def read_tick(rgb: bytes) -> int | None:
    """The stage's tick, or None when the image does not show a whole stage."""
    bits = 0
    for index in range(24):
        x = TICKS[0] + index % 8 * CELL + CELL // 2 - REGION[0]
        y = TICKS[1] + index // 8 * CELL + CELL // 2 - REGION[1]
        level = rgb[(y * REGION[2] + x) * 3 + 1]
        if 70 < level < 185:
            return None
        bits = bits << 1 | (level >= 185)
    tick = bits >> 8
    return tick if bits & 0xFF == (tick >> 8 ^ tick ^ 0xA5) & 0xFF else None


def area(rgb: bytes, rect: tuple[int, int, int, int]) -> Iterator[tuple[int, int, bytes]]:
    for y in range(rect[1], rect[1] + rect[3]):
        start = ((y - REGION[1]) * REGION[2] + rect[0] - REGION[0]) * 3
        for x in range(rect[2]):
            yield rect[0] + x, y, rgb[start + x * 3 : start + x * 3 + 3]


def measure(rgb: bytes) -> Row:
    """Compare the cursor and glow areas with a plain patch of the same image."""
    assert len(rgb) == REGION[2] * REGION[3] * 3
    plain = [
        sorted(p[c] for _, _, p in area(rgb, PLAIN))[PLAIN[2] * PLAIN[3] // 2] for c in (0, 1, 2)
    ]
    peak = 0
    strong: list[tuple[int, int]] = []
    for x, y, pixel in area(rgb, GLYPH):
        delta = max(abs(a - b) for a, b in zip(pixel, plain, strict=True))
        peak = max(peak, delta)
        if delta > STRONG:
            strong.append((x, y))
    shifts = [(p[0] - p[1]) - (plain[0] - plain[1]) for _, _, p in area(rgb, GLOW)]
    row: Row = {
        "tick": read_tick(rgb),
        "glyph_pixels": len(strong),
        "glyph_peak": peak,
        "glow_shift": round(sum(shifts) / len(shifts), 2),
    }
    if strong:
        row["glyph_at"] = [round(sum(p[i] for p in strong) / len(strong), 1) for i in (0, 1)]
    return row


def shown(row: Row) -> bool:
    """Both parts are there, and the glyph is at the target."""
    return (
        row["glyph_pixels"] >= GLYPH_PIXELS
        and row["glow_shift"] >= GLOW_SHIFT
        and all(abs(a - b) <= 8 for a, b in zip(row["glyph_at"], CURSOR, strict=True))
    )


def clean(row: Row) -> bool:
    """Neither part is there. Not the opposite of `shown`: a partial leak is neither."""
    return row["glyph_peak"] <= CLEAN_PEAK and abs(row["glow_shift"]) <= CLEAN_SHIFT


def expected(shot: Row) -> bool:
    """Whether a capture has the pixels it should. Only a display capture can
    hold another window's panel, so only there must a shareable one appear."""
    if shot["cursor"] == "shareable" and shot["capture"] == "display":
        return shown(shot)
    return clean(shot)


def after(tick: int, start: int) -> int:
    """Signed distance between two 16-bit ticks."""
    return (tick - start + 0x8000) % 0x10000 - 0x8000


def around(rows: list[Row], shot: Row) -> list[Row]:
    """The presented frames from just before a capture request to just after its reply."""
    start, end = (int(shot[k] / TICK_S) & 0xFFFF for k in ("started", "ended"))
    return [
        r
        for r in rows
        if r["tick"] is not None and after(r["tick"], start) >= -2 and after(r["tick"], end) <= 2
    ]


def judge(shot: Row, rows: list[Row]) -> str:
    """One capture's verdict against the frames the display presented around it."""
    if shot["tick"] is None:
        return "inconclusive: the capture does not show the stage"
    frames = around(rows, shot)
    ticks = [after(r["tick"], shot["tick"]) for r in frames]
    # One frame is a moment, not a span, even when it has the capture's tick.
    if not ticks or not min(ticks) <= 0 <= max(ticks) or min(ticks) == max(ticks):
        return "inconclusive: the presented frames do not span the capture"
    if shot["cursor"] == "off":
        if not all(map(clean, frames)):
            return "inconclusive: the display still showed a cursor"
    elif shot["cursor"] == "barrier":
        # The cursor leaves the display for the capture, then comes back.
        if not (shown(frames[0]) and any(map(clean, frames)) and shown(frames[-1])):
            return "fail: the display did not hide and restore the cursor"
    elif not all(map(shown, frames)):
        return "inconclusive: the cursor was not on the display throughout"
    return "pass" if expected(shot) else "fail: unexpected pixels in the capture"


def vnc_response(password: str, challenge: bytes) -> bytes:
    """Encrypt in this process, so that the password never reaches an argument list."""
    # VNC authentication is DES with each key byte's bits reversed.
    key = password.encode()[:8].ljust(8, b"\0")
    reversed_key = bytes(int(f"{byte:08b}"[::-1], 2) for byte in key)
    encrypt, des, ecb = 0, 1, 2
    out = ctypes.create_string_buffer(len(challenge))
    moved = ctypes.c_size_t()
    size = ctypes.c_size_t
    status = ctypes.CDLL("/usr/lib/libSystem.B.dylib").CCCrypt(
        *(encrypt, des, ecb, reversed_key, size(len(key)), None),
        *(challenge, size(len(challenge)), out, size(len(out)), ctypes.byref(moved)),
    )
    assert status == 0 and moved.value == len(challenge), f"CCCrypt failed: {status}"
    return out.raw


class Display:
    """The part of RFB 3.8 needed to poll one rectangle as raw pixels."""

    def __init__(self, url: str):
        parts = urlsplit(url)
        assert parts.hostname in ("127.0.0.1", "localhost") and parts.port, "loopback only"
        self.sock = socket.create_connection((parts.hostname, parts.port), timeout=10)
        self.wire = self.sock.makefile("rb")
        assert self.read(12).startswith(b"RFB 003.")
        self.sock.sendall(b"RFB 003.008\n")
        methods = self.read(self.read(1)[0])
        if 2 in methods:
            self.sock.sendall(b"\x02")
            self.sock.sendall(vnc_response(parts.password or "", self.read(16)))
        else:
            assert 1 in methods, f"unsupported RFB security {list(methods)}"
            self.sock.sendall(b"\x01")
        assert self.read(4) == bytes(4), "the display refused the password"
        self.sock.sendall(b"\x01")
        self.width, self.height = struct.unpack(">HH", self.read(4))
        self.read(16)
        self.read(struct.unpack(">I", self.read(4))[0])
        # 32-bit little-endian pixels, blue first. Virtualization's server kills
        # the guest if a client does not also accept desktop size changes.
        self.sock.sendall(
            struct.pack(">BxxxBBBBHHHBBBxxx", 0, 32, 24, 0, 1, 255, 255, 255, 16, 8, 0)
        )
        self.sock.sendall(struct.pack(">BxHii", 2, 2, 0, DESKTOP_SIZE))
        self.scale = self.width // DISPLAY[0]
        if (self.width, self.height) != tuple(v * self.scale for v in DISPLAY):
            raise ConnectionError(f"unexpected display {self.width} x {self.height}")

    def close(self) -> None:
        self.wire.close()
        self.sock.close()

    def read(self, count: int) -> bytes:
        data = self.wire.read(count)
        if len(data) != count:
            raise ConnectionError("the display closed the connection")
        return data

    def region(self) -> bytes:
        """The measured region as RGB, sampled to one pixel per display point."""
        x, y, width, height = (v * self.scale for v in REGION)
        self.sock.sendall(struct.pack(">BBHHHH", 3, 0, x, y, width, height))
        frame = bytearray(width * height * 4)
        missing = width * height
        while missing > 0:
            kind = self.read(1)[0]
            if kind == 2:
                continue
            if kind == 3:
                self.read(3)
                self.read(struct.unpack(">I", self.read(4))[0])
                continue
            assert kind == 0, f"unexpected RFB message {kind}"
            for _ in range(struct.unpack(">xH", self.read(3))[0]):
                left, top, w, h, encoding = struct.unpack(">HHHHi", self.read(12))
                if encoding == DESKTOP_SIZE:
                    if (w, h) != (self.width, self.height):
                        raise ConnectionError("the display changed size")
                    continue
                assert encoding == 0, f"unexpected RFB encoding {encoding}"
                for line in range(top, top + h):
                    data = self.read(w * 4)
                    if y <= line < y + height and x <= left and left + w <= x + width:
                        at = ((line - y) * width + left - x) * 4
                        frame[at : at + w * 4] = data
                        missing -= w
        rgb = bytearray(REGION[2] * REGION[3] * 3)
        for line in range(REGION[3]):
            start = line * self.scale * width * 4
            pixels = frame[start : start + width * 4]
            out = line * REGION[2] * 3
            for channel in range(3):
                rgb[out + channel : out + REGION[2] * 3 : 3] = pixels[2 - channel :: 4 * self.scale]
        return bytes(rgb)


def record(url: str, out: Path) -> None:
    for stop in (signal.SIGTERM, signal.SIGINT):
        signal.signal(stop, lambda *_: sys.exit())
    with out.open("w") as log:
        while True:
            # The server goes quiet while the screen is still and drops its
            # clients when the display is resized. Both happen before the stage
            # opens. A capture left without frames to span it is inconclusive.
            try:
                with closing(Display(url)) as display:
                    while True:
                        row = measure(display.region())
                        print(json.dumps({"time": time.time(), **row}), file=log, flush=True)
            except ConnectionRefusedError:
                raise
            except (TimeoutError, ConnectionError) as error:
                print(f"reconnecting: {error}", file=sys.stderr, flush=True)
                time.sleep(0.5)


def plan(excluded: bool) -> list[tuple[str, str]]:
    """Every capture a complete run takes, in order, as (capture, cursor)."""

    def series(cursor: str) -> list[tuple[str, str]]:
        return [("display", cursor), ("appshot", cursor)] * REPEATS

    return [
        *series("off"),
        *series("on" if excluded else "barrier"),
        *series("off"),
        *[("display", "shareable")] * REPEATS,
        ("appshot", "shareable"),
        *series("off"),
    ]


def verify(report: Row, rows: list[Row]) -> Row:
    # A suite that stopped early still saves its report, without the controls.
    excluded = report.get("capabilities", {}).get("capture_exclusion")
    taken = [(shot["capture"], shot["cursor"]) for shot in report["shots"]]
    complete = excluded is not None and taken == plan(excluded)
    results = [{**shot, "verdict": judge(shot, rows)} for shot in report["shots"]]
    # The edge glow breathes, so a changing level shows that the overlay was
    # still presenting new frames, not only the stage.
    live = [
        r["glow_shift"]
        for shot in report["shots"]
        if shot["cursor"] == "on"
        for r in around(rows, shot)
    ]
    moving = not live or max(live) - min(live) > 1
    return {
        **report,
        "shots": results,
        "presented_frames": len(rows),
        "glow_range": [min(live), max(live)] if live else None,
        "complete": complete,
        "pass": complete and moving and all(r["verdict"] == "pass" for r in results),
    }


def main() -> None:
    mode, source, rows = sys.argv[1:]
    if mode == "record":
        url = re.search(r"vnc://\S+?:\d+", Path(source).read_text())
        assert url, "no vnc:// URL in that file"
        record(url[0], Path(rows))
        return
    assert mode == "verify", __doc__
    result = verify(
        json.loads(Path(source).read_text()),
        [json.loads(line) for line in Path(rows).read_text().splitlines()],
    )
    print(json.dumps(result, indent=2))
    sys.exit(0 if result["pass"] else 1)


if __name__ == "__main__":
    main()
