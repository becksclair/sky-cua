"""Live foreground WebKit and Safari keyboard protection QA suite."""

from __future__ import annotations

import http.server
import json
import subprocess
import threading
import time
import urllib.parse
from typing import Any

from macos_qa.delivery import Desktop, Payload, control
from macos_qa.packaging import Cell
from macos_qa.probes import BUILD, EVIDENCE, Results, wait_for

HTML = """<!doctype html>
<html>
<head><meta charset="utf-8"><title>WebKit AX Probe</title></head>
<body>
  <textarea id="ta" aria-label="Plain textarea" rows="4" cols="30">abcdef</textarea><br>
  <input id="it" type="text" aria-label="Plain input" value="hello"><br>
  <input id="pw" type="password" aria-label="Password input" value="s3cr3t"><br>
  <input id="tp" type="text" aria-label="Flip input" value="s3cr3t"><br>
  <div id="rt" contenteditable="true" role="textbox" aria-label="Rich editor"></div>
  <div id="status">ready</div>
  <script>
    window.runCmd = function(cmd) {
      const ta = document.getElementById('ta');
      const it = document.getElementById('it');
      const pw = document.getElementById('pw');
      const tp = document.getElementById('tp');
      if (cmd === 'reset_ta') {
        ta.value = 'abcdef';
        ta.focus();
        ta.setSelectionRange(2, 2);
      } else if (cmd === 'focus_ta') {
        ta.focus();
      } else if (cmd === 'focus_it') {
        it.focus();
      } else if (cmd === 'pw_hidden') {
        pw.type = 'password';
        pw.value = 's3cr3t';
        pw.focus();
        pw.setSelectionRange(2, 2);
      } else if (cmd === 'pw_visible') {
        pw.type = 'text';
        pw.focus();
      } else if (cmd === 'pw_rehidden') {
        pw.type = 'password';
        pw.value = 's3cr3t';
        pw.focus();
        pw.setSelectionRange(2, 2);
      } else if (cmd === 'tp_text') {
        tp.type = 'text';
        tp.value = 's3cr3t';
        tp.focus();
        tp.setSelectionRange(2, 2);
      } else if (cmd === 'tp_password') {
        tp.type = 'password';
        tp.value = 's3cr3t';
        tp.focus();
        tp.setSelectionRange(2, 2);
      } else if (cmd === 'reset_rt') {
        const rt = document.getElementById('rt');
        rt.innerHTML = '<p>First 🎉 line</p><p>Second <b>Window</b> seat</p>';
        rt.focus();
        getSelection().collapse(rt.firstChild, 0);
      } else if (cmd === 'read') {
        // read only
      }
      return JSON.stringify({
        ta: { value: ta.value, start: ta.selectionStart, end: ta.selectionEnd },
        pw: { type: pw.type, value: pw.value, start: pw.selectionStart, end: pw.selectionEnd },
        tp: { type: tp.type, value: tp.value, start: tp.selectionStart, end: tp.selectionEnd },
        rt: document.getElementById('rt').innerHTML,
        active: document.activeElement ? document.activeElement.id : null,
      });
    };
    const params = new URLSearchParams(location.search);
    if (params.get('poll') === '1') {
      let lastSeq = 0;
      setInterval(async () => {
        try {
          const r = await fetch('/cmd?since=' + lastSeq);
          const data = await r.json();
          if (data.seq > lastSeq && data.cmd) {
            lastSeq = data.seq;
            const res = window.runCmd(data.cmd);
            await fetch('/ack?seq=' + lastSeq + '&res=' + encodeURIComponent(res));
          }
        } catch (e) {}
      }, 60);
    }
  </script>
</body>
</html>
"""


def _inspect(bin_path: str, pid: int) -> dict[str, Any]:
    out = subprocess.check_output([bin_path, "inspect", str(pid)], text=True, timeout=10)
    return json.loads(out)


def _wait_focus(
    bin_path: str,
    pid: int,
    expected_desc: str,
    *,
    secure: bool | None = None,
    timeout: float = 5.0,
) -> dict[str, Any]:
    deadline = time.monotonic() + timeout
    last: dict[str, Any] = {}
    while time.monotonic() < deadline:
        last = _inspect(bin_path, pid)
        focused = last.get("focused")
        if (
            isinstance(focused, dict)
            and focused.get("desc") == expected_desc
            and (secure is None or (focused.get("subrole") == "AXSecureTextField") == secure)
        ):
            return last
        time.sleep(0.08)
    raise AssertionError(f"Expected focus {expected_desc!r} (secure={secure}), got {last!r}")


def _dispatch(
    desktop: Desktop,
    cell: Cell,
    caller: str,
    window_id: int,
    pid: int,
    label: str,
    operation: str,
    args: dict[str, Any],
    *,
    expected_error: str | None = None,
) -> Payload:
    if caller == "mcp":
        shot = desktop.observe(window_id)
        fences = {"appshot_id": shot["appshot_id"], "snapshot_id": shot["snapshot_id"]}
        return desktop.call(
            "desktop_keyboard",
            expected_error=expected_error,
            operation=operation,
            **fences,
            **args,
        )
    cell(
        f"{label}-observe",
        f"""
        shot = await sky.get_app_state({{target: {{pid:{pid}, window_id:'{window_id}'}}, request_id: 'check'}});
        show(Boolean(shot.observation));
        """,
    )
    res = cell(
        label,
        f"""
        show(await sky.{operation}({{observation: shot.observation, ...{json.dumps(args)}}})
            .catch(e => ({{code: e.code, message: e.message, retry: e.retry}})));
        """,
    )
    if expected_error is not None:
        assert res.get("code") == expected_error, (label, res)
    else:
        assert res.get("success") is True or res.get("code") is None, (label, res)
    return res


def _refuse_shown_password(
    desktop: Desktop, cell: Cell, caller: str, window_id: int, pid: int, label: str
) -> None:
    """The page shows the password, so macOS reports an ordinary text field."""
    field = control(desktop.observe(window_id), "text", "Password input")
    assert "password" in field["state_flags"], field
    assert field.get("value") is None, field
    assert field["text"]["content_suppressed"] is True, field
    for op, args in (("type_text", {"text": "Z"}), ("press_key", {"key": "cmd+a"})):
        _dispatch(
            desktop,
            cell,
            caller,
            window_id,
            pid,
            f"{label}-{caller}-pw-shown-{op}",
            op,
            args,
            expected_error="ActionUnsupportedForEnvironment",
        )


def _correct_selected_word(
    desktop: Desktop, cell: Cell, window_id: int, pid: int, name: str, word: str, typed: str
) -> None:
    """Select one word by its place in the value, then type over it."""
    label = f"wk-select-{name.split()[0].lower()}"
    value = control(desktop.observe(window_id), "text", name)["value"]
    offset = len(value[: value.index(word)].encode("utf-16-le")) // 2
    result = cell(
        label,
        f"""
        shot = await sky.get_app_state({{target: {{pid:{pid}, window_id:'{window_id}'}}, request_id: 'check'}});
        {{
          const field = shot.appshot.semantic_projection.elements.find(
            e => e.name === {json.dumps(name)} && e.semantic_actions.includes('select_text'));
          show(field ? await sky.select_text({{observation: shot.observation,
            element_index: field.element_index, offset: {offset}, length: {len(word)}}})
            .catch(e => ({{code: e.code, message: e.message}})) : {{code: 'not offered'}});
        }}
        """,
    )
    assert result.get("success") is True, (label, result)
    field = control(desktop.observe(window_id), "text", name)
    assert field["text"]["selections"] == [
        {"start_offset": offset, "end_offset": offset + len(word)}
    ], field
    _dispatch(desktop, cell, "js", window_id, pid, f"{label}-type", "type_text", {"text": typed})


def _verify_observation(desktop: Desktop, window_id: int, label_prefix: str) -> None:
    shot = desktop.observe(window_id)
    (EVIDENCE / f"{label_prefix}-observe.json").write_text(json.dumps(shot, indent=2))
    ta = control(shot, "text", "Plain textarea")
    assert "password" not in ta["state_flags"], ta
    assert "protection_unknown" not in ta["state_flags"], ta
    assert ta["text"]["content_suppressed"] is False, ta
    assert ta.get("value") == "abcdef", ta

    it = control(shot, "text", "Plain input")
    assert "password" not in it["state_flags"], it
    assert "protection_unknown" not in it["state_flags"], it
    assert it["text"]["content_suppressed"] is False, it

    pw = control(shot, "text", "Password input")
    assert "password" in pw["state_flags"], pw
    assert "protection_unknown" not in pw["state_flags"], pw
    assert pw.get("value") is None, pw
    assert pw["text"]["content_suppressed"] is True, pw


def run_webkit_foreground(desktop: Desktop, cell: Cell, report: Results) -> None:
    bin_path = str(BUILD / "WebKitProbe")
    state: dict[str, Any] = {"seq": 0, "cmd": None, "ack_seq": 0, "ack_res": ""}

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: object) -> None:
            pass

        def do_GET(self) -> None:
            parsed = urllib.parse.urlparse(self.path)
            if parsed.path == "/probe.html":
                body = HTML.encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            elif parsed.path == "/cmd":
                body = json.dumps({"seq": state["seq"], "cmd": state["cmd"]}).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(body)
            elif parsed.path == "/ack":
                qs = urllib.parse.parse_qs(parsed.query)
                state["ack_seq"] = int(qs.get("seq", ["0"])[0])
                state["ack_res"] = qs.get("res", [""])[0]
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"ok")
            else:
                self.send_response(404)
                self.end_headers()

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    port = server.server_address[1]
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{port}/probe.html"

    try:
        _run_wkwebview(bin_path, url, desktop, cell, report)
        _run_safari(bin_path, url, state, desktop, cell, report)
    finally:
        server.shutdown()
    assert not any(v.startswith("FAIL") for v in report.results.values()), report.results


def _run_wkwebview(bin_path: str, url: str, desktop: Desktop, cell: Cell, report: Results) -> None:
    proc = subprocess.Popen(
        [bin_path, "host", url],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        bufsize=1,
    )
    try:
        assert proc.stdout is not None and proc.stdin is not None
        ready = proc.stdout.readline().strip()
        assert ready.startswith("READY:"), f"unexpected: {ready}"
        pid = int(ready.split(":")[1])

        def send(line: str) -> dict[str, Any]:
            assert proc.stdin is not None and proc.stdout is not None
            proc.stdin.write(line + "\n")
            proc.stdin.flush()
            reply = json.loads(proc.stdout.readline())
            assert reply.get("ok"), reply
            return reply

        def js_cmd(cmd: str) -> dict[str, Any]:
            reply = send(f"js:window.runCmd('{cmd}')")
            return json.loads(reply["result"])

        wait_for(
            lambda: (
                send("js:typeof window.runCmd === 'function' ? 'yes' : 'no'")["result"] == "yes"
            ),
            "WKWebView page load",
            seconds=10,
        )
        window_id = desktop.window(pid, "WebKitProbeHost")
        desktop.call("activate_window", window_id=str(window_id))
        time.sleep(0.3)

        def focus_web_ta() -> None:
            send("focus:web")
            shot = desktop.observe(window_id)
            ta = control(shot, "text", "Plain textarea")
            _, pixels = desktop.point(shot, ta)
            desktop.call(
                "desktop_pointer",
                operation="click",
                x=pixels["x"],
                y=pixels["y"],
                appshot_id=shot["appshot_id"],
                snapshot_id=shot["snapshot_id"],
            )
            js_cmd("reset_ta")

        focus_web_ta()
        ta_ax = _wait_focus(bin_path, pid, "Plain textarea", secure=False)
        assert ta_ax["focused"]["protectedErr"] == -25212, ta_ax
        assert ta_ax["focused"]["namesErr"] == 0, ta_ax
        assert ta_ax["focused"]["namesHasRole"] is True, ta_ax
        assert ta_ax["focused"]["namesHasProtected"] is False, ta_ax
        _verify_observation(desktop, window_id, "wkwebview")
        shot = desktop.observe(window_id)
        prot_appkit = control(shot, "text", "AppKit protected")
        assert "password" in prot_appkit["state_flags"], prot_appkit
        assert prot_appkit.get("value") is None, prot_appkit
        assert prot_appkit["text"]["content_suppressed"] is True, prot_appkit
        report.record("wkwebview-observation", "PASS")

        # Text in the middle of a web editor can be corrected without losing its formatting.
        focus_web_ta()
        _correct_selected_word(desktop, cell, window_id, pid, "Plain textarea", "cd", "XY")
        dom = js_cmd("read")
        assert dom["ta"] == {"value": "abXYef", "start": 4, "end": 4}, dom
        js_cmd("reset_rt")
        _correct_selected_word(desktop, cell, window_id, pid, "Rich editor", "Window", "Aisle")
        dom = js_cmd("read")
        assert dom["rt"] == "<p>First 🎉 line</p><p>Second <b>Aisle</b> seat</p>", dom
        report.record("wkwebview-select-text-corrects-a-word", "PASS")

        for caller in ("mcp", "js"):
            # Ordinary WKWebView textarea: type_text, press_key, Cmd+A, Cmd+Up, Cmd+Down
            focus_web_ta()
            _wait_focus(bin_path, pid, "Plain textarea", secure=False)
            _dispatch(
                desktop,
                cell,
                caller,
                window_id,
                pid,
                f"wk-{caller}-ta-type",
                "type_text",
                {"text": "Z"},
            )
            dom = js_cmd("read")
            assert dom["ta"] == {"value": "abZcdef", "start": 3, "end": 3}, dom

            _dispatch(
                desktop,
                cell,
                caller,
                window_id,
                pid,
                f"wk-{caller}-ta-key",
                "press_key",
                {"key": "x"},
            )
            dom = js_cmd("read")
            assert dom["ta"] == {"value": "abZxcdef", "start": 4, "end": 4}, dom

            _dispatch(
                desktop,
                cell,
                caller,
                window_id,
                pid,
                f"wk-{caller}-ta-cmd-a",
                "press_key",
                {"key": "cmd+a"},
            )
            dom = js_cmd("read")
            assert dom["ta"] == {"value": "abZxcdef", "start": 0, "end": 8}, dom

            _dispatch(
                desktop,
                cell,
                caller,
                window_id,
                pid,
                f"wk-{caller}-ta-cmd-up",
                "press_key",
                {"key": "cmd+up"},
            )
            dom = js_cmd("read")
            assert dom["ta"] == {"value": "abZxcdef", "start": 0, "end": 0}, dom

            _dispatch(
                desktop,
                cell,
                caller,
                window_id,
                pid,
                f"wk-{caller}-ta-cmd-down",
                "press_key",
                {"key": "cmd+down"},
            )
            dom = js_cmd("read")
            assert dom["ta"] == {"value": "abZxcdef", "start": 8, "end": 8}, dom
            report.record(f"wkwebview-{caller}-ordinary-textarea", "PASS")

            # Password input (initial hidden)
            js_cmd("pw_hidden")
            pw_ax = _wait_focus(bin_path, pid, "Password input", secure=True)
            assert pw_ax["secureEventInput"] is True, pw_ax
            for op, args in (
                ("type_text", {"text": "Z"}),
                ("press_key", {"key": "x"}),
                ("press_key", {"key": "cmd+a"}),
            ):
                _dispatch(
                    desktop,
                    cell,
                    caller,
                    window_id,
                    pid,
                    f"wk-{caller}-pw-hidden-{op}",
                    op,
                    args,
                    expected_error="ActionUnsupportedForEnvironment",
                )
            dom = js_cmd("read")
            assert dom["pw"] == {"type": "password", "value": "s3cr3t", "start": 2, "end": 2}, dom
            report.record(f"wkwebview-{caller}-password-hidden-refused", "PASS")

            # Password toggled hidden -> visible -> hidden
            js_cmd("pw_visible")
            _wait_focus(bin_path, pid, "Password input", secure=False)
            _refuse_shown_password(desktop, cell, caller, window_id, pid, "wk")
            dom = js_cmd("read")
            assert (dom["pw"]["type"], dom["pw"]["value"]) == ("text", "s3cr3t"), dom
            report.record(f"wkwebview-{caller}-password-shown-refused", "PASS")
            js_cmd("pw_rehidden")
            pw_re_ax = _wait_focus(bin_path, pid, "Password input", secure=True)
            assert pw_re_ax["secureEventInput"] is True, pw_re_ax
            for op, args in (("type_text", {"text": "Z"}), ("press_key", {"key": "cmd+a"})):
                _dispatch(
                    desktop,
                    cell,
                    caller,
                    window_id,
                    pid,
                    f"wk-{caller}-pw-rehidden-{op}",
                    op,
                    args,
                    expected_error="ActionUnsupportedForEnvironment",
                )
            dom = js_cmd("read")
            assert dom["pw"] == {"type": "password", "value": "s3cr3t", "start": 2, "end": 2}, dom
            report.record(f"wkwebview-{caller}-password-toggled-refused", "PASS")

            # Plain text input dynamically flipped to password
            js_cmd("tp_text")
            _wait_focus(bin_path, pid, "Flip input", secure=False)
            js_cmd("tp_password")
            _wait_focus(bin_path, pid, "Flip input", secure=True)
            for op, args in (("type_text", {"text": "Z"}), ("press_key", {"key": "cmd+a"})):
                _dispatch(
                    desktop,
                    cell,
                    caller,
                    window_id,
                    pid,
                    f"wk-{caller}-tp-password-{op}",
                    op,
                    args,
                    expected_error="ActionUnsupportedForEnvironment",
                )
            dom = js_cmd("read")
            assert dom["tp"] == {"type": "password", "value": "s3cr3t", "start": 2, "end": 2}, dom
            report.record(f"wkwebview-{caller}-text-flipped-password-refused", "PASS")

            # AppKit protected NSTextView still refused
            send("focus:appkit_protected")
            _wait_focus(bin_path, pid, "AppKit protected", secure=False)
            for op, args in (("type_text", {"text": "Z"}), ("press_key", {"key": "cmd+a"})):
                _dispatch(
                    desktop,
                    cell,
                    caller,
                    window_id,
                    pid,
                    f"wk-{caller}-appkit-protected-{op}",
                    op,
                    args,
                    expected_error="ActionUnsupportedForEnvironment",
                )
            after_prot = send("read:appkit_protected")
            assert after_prot["value"] == "protected appkit" and after_prot["sel"] == [2, 0], (
                after_prot
            )
            report.record(f"wkwebview-{caller}-appkit-protected-refused", "PASS")

        proc.stdin.write("quit\n")
        proc.stdin.flush()
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except Exception:
            proc.kill()


def _run_safari(
    bin_path: str,
    url: str,
    state: dict[str, Any],
    desktop: Desktop,
    cell: Cell,
    report: Results,
) -> None:
    subprocess.run(["osascript", "-e", 'tell application "Safari" to quit'], check=False)
    time.sleep(0.5)
    subprocess.run(["open", "-a", "Safari", f"{url}?poll=1"], check=True)

    def safari_pid() -> int | None:
        p = subprocess.run(["pgrep", "-x", "Safari"], capture_output=True, text=True)
        if p.returncode == 0 and p.stdout.strip():
            return int(p.stdout.strip().splitlines()[0])
        return None

    try:
        wait_for(lambda: safari_pid() is not None, "Safari launch", seconds=15)
        pid = safari_pid()
        assert pid is not None
        subprocess.run(["osascript", "-e", 'tell application "Safari" to activate'], check=False)

        def js_cmd(cmd: str) -> dict[str, Any]:
            state["seq"] += 1
            state["cmd"] = cmd
            seq = state["seq"]
            wait_for(lambda: state["ack_seq"] >= seq, f"Safari cmd {cmd}", seconds=15)
            return json.loads(state["ack_res"])

        js_cmd("reset_ta")
        window_id: int | None = None

        def find_safari_window() -> bool:
            nonlocal window_id
            try:
                window_id = desktop.window(pid, "WebKit AX Probe")
                return True
            except AssertionError:
                return False

        wait_for(find_safari_window, "Safari window title", seconds=10)
        assert window_id is not None
        safari_window = window_id
        # Wait for Safari's AXWebArea to populate, then click to move focus out of the address bar.
        shot: Payload = {}

        def safari_ax_ready() -> bool:
            nonlocal shot
            shot = desktop.observe(safari_window)
            return any(
                e.get("role") == "text" and e.get("name") == "Plain textarea"
                for e in shot["elements"]
            )

        wait_for(safari_ax_ready, "Safari web area AX controls", seconds=10)
        ta = control(shot, "text", "Plain textarea")
        _, pixels = desktop.point(shot, ta)
        desktop.call(
            "desktop_pointer",
            operation="click",
            x=pixels["x"],
            y=pixels["y"],
            appshot_id=shot["appshot_id"],
            snapshot_id=shot["snapshot_id"],
        )
        js_cmd("reset_ta")
        ta_ax = _wait_focus(bin_path, pid, "Plain textarea", secure=False)
        assert ta_ax["focused"]["protectedErr"] == -25212, ta_ax
        assert ta_ax["focused"]["namesErr"] == 0, ta_ax
        assert ta_ax["focused"]["namesHasRole"] is True, ta_ax
        assert ta_ax["focused"]["namesHasProtected"] is False, ta_ax
        _verify_observation(desktop, window_id, "safari")
        report.record("safari-observation", "PASS")

        for caller in ("mcp", "js"):
            js_cmd("reset_ta")
            _wait_focus(bin_path, pid, "Plain textarea", secure=False)
            _dispatch(
                desktop,
                cell,
                caller,
                window_id,
                pid,
                f"safari-{caller}-ta-type",
                "type_text",
                {"text": "Z"},
            )
            dom = js_cmd("read")
            assert dom["ta"] == {"value": "abZcdef", "start": 3, "end": 3}, dom

            _dispatch(
                desktop,
                cell,
                caller,
                window_id,
                pid,
                f"safari-{caller}-ta-key",
                "press_key",
                {"key": "x"},
            )
            dom = js_cmd("read")
            assert dom["ta"] == {"value": "abZxcdef", "start": 4, "end": 4}, dom

            _dispatch(
                desktop,
                cell,
                caller,
                window_id,
                pid,
                f"safari-{caller}-ta-cmd-a",
                "press_key",
                {"key": "cmd+a"},
            )
            dom = js_cmd("read")
            assert dom["ta"] == {"value": "abZxcdef", "start": 0, "end": 8}, dom

            _dispatch(
                desktop,
                cell,
                caller,
                window_id,
                pid,
                f"safari-{caller}-ta-cmd-up",
                "press_key",
                {"key": "cmd+up"},
            )
            dom = js_cmd("read")
            assert dom["ta"] == {"value": "abZxcdef", "start": 0, "end": 0}, dom

            _dispatch(
                desktop,
                cell,
                caller,
                window_id,
                pid,
                f"safari-{caller}-ta-cmd-down",
                "press_key",
                {"key": "cmd+down"},
            )
            dom = js_cmd("read")
            assert dom["ta"] == {"value": "abZxcdef", "start": 8, "end": 8}, dom
            report.record(f"safari-{caller}-ordinary-textarea", "PASS")

            # Password hidden and toggled hidden -> visible -> hidden
            js_cmd("pw_hidden")
            pw_ax = _wait_focus(bin_path, pid, "Password input", secure=True)
            assert pw_ax["secureEventInput"] is True, pw_ax
            for op, args in (
                ("type_text", {"text": "Z"}),
                ("press_key", {"key": "x"}),
                ("press_key", {"key": "cmd+a"}),
            ):
                _dispatch(
                    desktop,
                    cell,
                    caller,
                    window_id,
                    pid,
                    f"safari-{caller}-pw-hidden-{op}",
                    op,
                    args,
                    expected_error="ActionUnsupportedForEnvironment",
                )
            dom = js_cmd("read")
            assert dom["pw"] == {"type": "password", "value": "s3cr3t", "start": 2, "end": 2}, dom

            js_cmd("pw_visible")
            _wait_focus(bin_path, pid, "Password input", secure=False)
            _refuse_shown_password(desktop, cell, caller, window_id, pid, "safari")
            dom = js_cmd("read")
            assert (dom["pw"]["type"], dom["pw"]["value"]) == ("text", "s3cr3t"), dom
            report.record(f"safari-{caller}-password-shown-refused", "PASS")
            js_cmd("pw_rehidden")
            _wait_focus(bin_path, pid, "Password input", secure=True)
            for op, args in (("type_text", {"text": "Z"}), ("press_key", {"key": "cmd+a"})):
                _dispatch(
                    desktop,
                    cell,
                    caller,
                    window_id,
                    pid,
                    f"safari-{caller}-pw-rehidden-{op}",
                    op,
                    args,
                    expected_error="ActionUnsupportedForEnvironment",
                )
            dom = js_cmd("read")
            assert dom["pw"] == {"type": "password", "value": "s3cr3t", "start": 2, "end": 2}, dom
            report.record(f"safari-{caller}-password-refused", "PASS")
    finally:
        subprocess.run(["osascript", "-e", 'tell application "Safari" to quit'], check=False)
