"""Paired Chromium acceptance inside a disposable Sky Box guest."""

import base64
import hashlib
import json
import os
import re
import signal
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
from collections.abc import Iterator
from contextlib import ExitStack, closing, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import ClassVar

from _browser_control_acceptance import selected_browser, verify_callers
from _mcp_stdio import McpClient
from live_desktop_smoke import grouped_structured_result
from macos_qa.packaging import executable, service_pid, verify_node
from macos_qa.probes import BUILD, EVIDENCE, ROOT, wait_for


class Fixture(BaseHTTPRequestHandler):
    profile_clicks: ClassVar[list[str]] = []
    profile_loads = 0
    marked: ClassVar[set[str]] = set()
    brave_pages: ClassVar[list[str]] = []
    clicks = 0
    inputs: ClassVar[list[str]] = []
    visits: ClassVar[list[str]] = []
    locator_hits: ClassVar[list[str]] = []
    visible = 0
    lost = False

    def do_GET(self) -> None:
        if self.path.startswith("/hit/"):
            Fixture.locator_hits.append(self.path)
        if self.path == "/hits":
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps(Fixture.locator_hits).encode())
            return
        if self.path == "/click":
            Fixture.clicks += 1
        if self.path.startswith("/typed/"):
            Fixture.inputs.append(self.path)
        if self.path.startswith("/owner/") or self.path == "/foreign":
            Fixture.visits.append(self.path)
        if self.path == "/visible":
            Fixture.visible += 1
        if self.path == "/hidden":
            Fixture.lost = True
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.end_headers()
        if self.path in ("/default-launch", "/work-launch", "/check-launch"):
            self.wfile.write(b"""<script>
            function report() {
              const page = location.pathname;
              if (page === '/work-launch' && !document.hasFocus()) return setTimeout(report, 100);
              if (page !== '/check-launch') localStorage.marker = page;
              fetch('/brave' + localStorage.marker);
            }
            report();
            </script>""")
        if self.path.startswith("/brave"):
            Fixture.brave_pages.append(self.path)
        if self.path in ("/personal", "/work"):
            self.wfile.write(
                f"<script>localStorage.side='{self.path[1:]}';fetch('/ready{self.path}')</script>".encode()
            )
        if self.path.startswith("/ready/"):
            Fixture.marked.add(self.path.removeprefix("/ready"))
        if self.path.startswith("/clicked/"):
            Fixture.profile_clicks.append(self.path)
        if self.path == "/profile-counter":
            Fixture.profile_loads += 1
            self.wfile.write(b"""<h1 id="output">Counter 0</h1>
              <button onclick="output.innerText='Counter 1';fetch('/clicked/'+localStorage.side)">Increment</button>""")
        if self.path == "/foreground":
            self.wfile.write(b"""<title>Sky foreground</title><h1>Foreground</h1>
              <script>setInterval(()=>fetch(document.hidden?'/hidden':'/visible'),200)</script>""")
        if self.path == "/locators":
            self.wfile.write(b"""<title>Locator fixture</title>
              <section id="scope">
                <button data-testid="save" onclick="fetch('/hit/save')">Save</button>
                <button hidden data-testid="save" onclick="fetch('/hit/hidden')">Omitted</button>
              </section>
              <button onclick="fetch('/hit/other')">Save</button>
              <button id="changing" onclick="fetch('/hit/changing')">Changing</button>
              <button onclick="this.after(changing.cloneNode(true))">Duplicate</button>
              <button ondblclick="fetch('/hit/double')">Twice</button>
              <label>City<input placeholder="Town"></label>
              <iframe srcdoc="<button onclick=&quot;fetch('/hit/frame')&quot;>Save</button>"></iframe>""")
        if self.path == "/counter":
            self.wfile.write(b"""<title>Sky counter</title><h1 id="output">Counter 0</h1>
              <button onclick="output.innerText='Counter '+(++window.count);decoy.focus();fetch('/click')">Increment</button>
              <input aria-label="Decoy" id="decoy" value="untouched">
              <input aria-label="Message" id="message">
              <h2 id="receipt">Waiting</h2>
              <script>
              window.count = 0;
              const events = [];
              decoy.onfocus = () => events.push("decoy");
              message.onfocus = () => events.push("message");
              document.oninput = event => {
                events.push("input", event.target.id, document.activeElement.id, message.value, decoy.value);
                receipt.innerText = events.join(" ");
                fetch("/typed/" + events.join("/"));
              };
              </script>""")

    def log_message(self, format: str, *args: object) -> None:
        pass


def verify_browse() -> None:
    assert os.environ["SKY_BOX"] == "1" and ROOT.parent == Path("/Users/admin/sky-box")
    with ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory(dir="/tmp"))).resolve()
        home = root / "home"
        home.mkdir()
        config = root / "sky.toml"
        service = root / "service.sock"
        install = home / ".local/share/sky-cua"
        sky = home / ".local/bin/sky-cua-client"
        browse = BUILD / "bin/browse"
        env = {
            "HOME": str(home),
            "PATH": "/usr/bin:/bin",
            "TMPDIR": str(root),
            "SKY_CUA_SERVICE_SOCKET_PATH": str(service),
            "XDG_RUNTIME_DIR": str(root),
            "SKY_CUA_CODEX_BROWSER_SOCKET_PATH": str(root / "browser.sock"),
            "SKY_CUA_CONFIG_PATH": str(config),
            "SKY_CUA_SURFACES": "browser",
            "SKY_CUA_REPO_ROOT": str(install),
            "SKY_CUA_PHONE_DIRECT": "0",
            "OPENCODE_BROWSER_AUTO_UPDATE": "off",
            "OPENCODE_BROWSER_PORT": "19990",
        }
        ext = root / "extension"
        ext.mkdir()
        for archive, destination in [
            ("Browse.tar", ext),
            ("Chromium.tar", root),
            ("sky-cua-darwin-arm64.tar.gz", root),
        ]:
            with tarfile.open(BUILD / archive) as source:
                source.extractall(destination, filter="data")
        manifest = json.loads((ext / "manifest.json").read_text())
        assert manifest["name"] == "OpenCode Browse"
        digest = hashlib.sha256(base64.b64decode(manifest["key"])).hexdigest()[:32]
        extension_id = digest.translate(str.maketrans("0123456789abcdef", "abcdefghijklmnop"))
        chrome = next(root.glob("*.app/Contents/MacOS/Google Chrome for Testing"))
        server = stack.enter_context(closing_server())
        url = f"http://127.0.0.1:{server.server_port}"

        def relay_status(*, tools: bool = False, close_tabs: dict[str, str] | None = None):
            with subprocess.Popen(
                [browse, "mcp", "--tools", "plain"],
                env=env,
                cwd=root,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                text=True,
            ) as peer:
                assert peer.stdin and peer.stdout

                def rpc(i, method, params):
                    assert peer.stdout
                    print(
                        json.dumps({"jsonrpc": "2.0", "id": i, "method": method, "params": params}),
                        file=peer.stdin,
                        flush=True,
                    )
                    return json.loads(peer.stdout.readline())["result"]

                rpc(
                    1,
                    "initialize",
                    {
                        "protocolVersion": "2025-11-25",
                        "capabilities": {},
                        "clientInfo": {"name": "sky-cua", "version": "1"},
                    },
                )
                print(
                    '{"jsonrpc":"2.0","method":"notifications/initialized"}',
                    file=peer.stdin,
                    flush=True,
                )
                if tools:
                    print(
                        "Browse tools",
                        sorted(t["name"] for t in rpc(2, "tools/list", {})["tools"]),
                        flush=True,
                    )
                result = rpc(3, "tools/call", {"name": "status", "arguments": {}})
                status = json.loads(result["content"][0]["text"])
                if close_tabs is not None:
                    # The public Sky MCP catalog has no close tool. Verify every
                    # guest agent handle and URL before closing anything.
                    expected = {
                        key.rsplit("-", 1)[0]: url + path for key, path in close_tabs.items()
                    }
                    assert len(status["tabs"]) == len(expected)
                    for tab in status["tabs"]:
                        assert tab["lent"] is False and tab["url"] == expected[tab["id"]]
                        assert tab["browser"] == profile["id"] and tab["id"].startswith("sky-")
                    for i, tab in enumerate(status["tabs"], 4):
                        closed = rpc(
                            i,
                            "tools/call",
                            {"name": "tabs", "arguments": {"action": "close", "tab": tab["id"]}},
                        )
                        assert json.loads(closed["content"][0]["text"])["closed"] == [tab["tab"]]
                peer.stdin.close()
                return status

        from macos_qa.browse_profiles import verify_brave_launch, verify_profiles

        status = relay_status(tools=True)

        def stop_relay():
            relay_pid = status["relay"]["pid"]
            if executable(relay_pid) == browse:
                os.kill(relay_pid, signal.SIGTERM)

        stack.callback(stop_relay)
        launch = [
            chrome,
            f"--user-data-dir={root}/profile",
            "--no-first-run",
            "--force-renderer-accessibility",
            "--no-default-browser-check",
            f"--disable-extensions-except={ext}",
            f"--load-extension={ext}",
        ]

        def start(launch, *, pair_extension=True):
            browser = subprocess.Popen(
                [*launch, "about:blank"],
                cwd=root,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            stack.callback(browser.terminate)
            time.sleep(6)
            assert browser.poll() is None, f"Guest Chrome exited {browser.returncode}"
            if not pair_extension:
                return browser
            pair = subprocess.Popen(
                [browse, "pair", "--wait-seconds", "45"],
                env=env,
                cwd=root,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
            )
            stack.callback(pair.terminate)
            assert pair.stdout
            code = re.search(r"Pairing code: ([A-Za-z0-9-]+)", pair.stdout.readline())
            assert code, "Guest Browse failed to offer pairing"
            # Browse's public onboarding link consumes the guest-only code once.
            setup = subprocess.run(
                [
                    *launch,
                    f"chrome-extension://{extension_id}/welcome.html#code={code[1]}&port=19990",
                ],
                cwd=root,
                capture_output=True,
            )
            assert setup.returncode == 0, "Extension onboarding page failed to open"
            assert pair.wait(timeout=55) == 0, "Extension onboarding did not complete"

            return browser

        browser = start(launch)
        status = relay_status()
        (profile,) = status["extension"]["browsers"]
        assert profile["connected"] and profile["driver"] == "cdp-extension"
        assert profile["version"] == manifest["version"]
        print(
            "Browse CLI and extension", status["relay"]["version"], profile["version"], flush=True
        )
        config.write_text(
            f'[browser_control]\nmode = "browse"\nbrowse_binary = {json.dumps(str(browse))}\n'
        )

        def install_payload(source: Path):
            subprocess.run(
                [sys.executable, "-B", source / "sky-cua-darwin-arm64/install.py", "install"],
                env=env,
                cwd=root,
                check=True,
                timeout=45,
                capture_output=True,
            )

        def previous_desktop():
            config.write_text("")
            install_payload(root / "previous")
            # Old desktop-only releases shipped no Browser client.
            client = Path("browser/browser-client.mjs")
            shipped = (root / "previous/sky-cua-darwin-arm64" / client).exists()
            assert (install / client).exists() == shipped
            desktop_env = {**env, "SKY_CUA_SURFACES": "desktop"}
            desktop_env.pop("SKY_CUA_CODEX_BROWSER_SOCKET_PATH")
            subprocess.run(
                [sky, "health"],
                env=desktop_env,
                cwd=root,
                check=True,
                timeout=30,
                capture_output=True,
            )
            pid = service_pid(service)
            assert executable(pid).is_relative_to(install)
            stop_service(service, pid)

        previous = BUILD / "previous.tar.gz"
        if previous.exists():
            with tarfile.open(previous) as source:
                source.extractall(root / "previous", filter="data")
            saved = config.read_text()
            previous_desktop()
            config.write_text(saved)
            print("PASS previous desktop health before upgrade", flush=True)
        install_payload(root)
        verify_node(install, sky.parent / "node_repl")
        assert (
            not (install / "browser/native-host").exists()
            and not (install / "resources/chrome-extension").exists()
        )
        js = [
            install / "bin/node",
            Path(__file__).with_suffix(".mjs"),
            install,
            url + "/counter",
            profile["name"],
            EVIDENCE / "counter.png",
        ]

        @contextmanager
        def desktop(expected=profile):
            with closing(
                McpClient([str(sky), "mcp"], base_env=env, cwd=root, gate_deploy=False)
            ) as client:
                client.initialize()
                assert "browser_open" in {t["name"] for t in client.tools_list()}
                result = client.tools_call(3, "status", {"component": "browser"})
                pid = service_pid(service)
                assert executable(pid).is_relative_to(install)
                try:
                    assert not result.get("isError"), "Sky Browse discovery failed"
                    selected_browser(
                        grouped_structured_result(result),
                        expected,
                        relay_status()["relay"]["instanceId"],
                    )
                    assert (
                        executable(client.proc.pid)
                        == install / "bin/runtimes/darwin-arm64/sky-cua-client"
                    )
                    report = json.loads(
                        subprocess.check_output([sky, "doctor"], cwd=root, env=env, timeout=30)
                    )
                    assert any(c["name"] == "opencode_browse" and c["ok"] for c in report["checks"])
                    assert service_pid(service) == pid
                    listed = client.tools_call(
                        4, "list_resources", {"surface": "browser", "resource": "tabs"}
                    )
                    assert not listed.get("isError"), "MCP tab list failed"
                    print(
                        "PASS installed Sky client, service, doctor and browser discovery",
                        flush=True,
                    )
                    yield pid, client
                finally:
                    stop_service(service, pid)

        def upgrade():
            from macos_qa.upgrade import seed_repl

            # Setup used the complete archive to create real disposable bindings.
            # Put the old standalone component at the same path for the upgrade.
            install.rename(root / "setup-runtime")
            seed_repl(install)
            install_payload(root)

        browser = verify_profiles(
            root,
            env,
            config,
            sky,
            service,
            launch,
            browser,
            start,
            relay_status,
            desktop,
            url,
            profile,
            js,
            upgrade if (BUILD / "node-only.tar.gz").exists() else None,
        )
        subprocess.run(
            [*launch, url + "/foreground"], cwd=root, check=True, timeout=10, capture_output=True
        )
        for _ in range(50):
            if Fixture.visible:
                break
            time.sleep(0.2)
        assert Fixture.visible
        before = Fixture.visible
        with desktop() as (first_pid, _):
            subprocess.run([*js, "create"], cwd=root, env=env, check=True, timeout=90)
            assert Fixture.locator_hits == ["/hit/save", "/hit/double"]
            assert Fixture.clicks == 1 and Fixture.visible > before and not Fixture.lost
            print("PASS one server-side counter increment and foreground retained", flush=True)
        (target,) = relay_status()["tabs"]
        original = status["relay"]["instanceId"]
        subprocess.run(
            [browse, "restart"], env=env, cwd=root, check=True, timeout=30, capture_output=True
        )
        for _ in range(40):
            status = relay_status()
            if status["tabs"]:
                break
            time.sleep(0.25)
        assert status["relay"]["instanceId"] != original
        (recovered,) = status["tabs"]
        assert recovered["targetId"] == target["targetId"]
        with desktop() as (second_pid, client):
            assert first_pid != second_pid
            subprocess.run([*js, "restart"], cwd=root, env=env, check=True, timeout=45)
            assert not relay_status()["tabs"]
            assert Fixture.clicks == 1 and not Fixture.lost

            before = Fixture.visible
            tab_id = verify_mcp_click(client, url + "/counter")
            assert Fixture.clicks == 2 and Fixture.visible > before and not Fixture.lost
            relay_status(close_tabs={tab_id: "/counter"})
            assert not relay_status()["tabs"]
            print(
                "PASS installed MCP ref click, stale refusal and one independent increment",
                flush=True,
            )

            def press_toolbar():
                subprocess.run(
                    [BUILD / "BrowseToolbar", str(browser.pid), chrome], check=True, timeout=6
                )

            press_toolbar()
            for _ in range(40):
                if any(t["lent"] for t in relay_status()["tabs"]):
                    break
                time.sleep(0.2)
            else:
                raise AssertionError("Toolbar did not lend the fixture tab")
            with subprocess.Popen([*js, "lend"], env=env, cwd=root) as child:
                try:
                    for _ in range(40):
                        if child.poll() is not None:
                            break
                        if any(t.get("handoff") for t in relay_status()["tabs"]):
                            press_toolbar()
                            break
                        time.sleep(0.2)
                    assert child.wait(timeout=25) == 0
                finally:
                    child.terminate()
            before = Fixture.visible
            time.sleep(0.5)
            assert Fixture.visible > before and not relay_status()["tabs"]
            print("PASS user tab still visible, no leftover Browse tabs", flush=True)

            def connect(previous=None):
                return verify_callers(
                    service,
                    Path(env["SKY_CUA_CODEX_BROWSER_SOCKET_PATH"]),
                    url,
                    profile,
                    status["relay"]["instanceId"],
                    previous,
                )

            def targets():
                return {tab["id"]: tab["targetId"] for tab in relay_status()["tabs"]}

            generation, owners = connect()
            original_targets = targets()
            assert connect(owners)[0] == generation
            assert targets() == original_targets and service_pid(service) == second_pid
        with desktop() as (third_pid, _):
            assert third_pid != second_pid and connect(owners)[0] != generation
            assert targets() == original_targets
            paths = {tab: "/owner/" + name for name, tab in owners.items()}
            assert sorted(Fixture.visits) == sorted(paths.values())
            relay_status(close_tabs=paths)
            assert not relay_status()["tabs"] and not Fixture.lost
            print(
                "PASS three owners, foreign refusals, ping, reconnect and Sky-only restart",
                flush=True,
            )
        if previous.exists():
            previous_desktop()
            assert relay_status()["extension"]["browsers"][0]["id"] == profile["id"]
            print(
                "PASS previous desktop health after rollback, paired profile retained", flush=True
            )

        if (BUILD / "Brave.tar").exists():
            with tarfile.open(BUILD / "Brave.tar") as source:
                source.extractall(root / "brave", filter="data")
            verify_brave_launch(root, url)


def verify_mcp_click(client: McpClient, url: str) -> str:
    opened = client.tools_call(5, "browser_open", {"target": "user_chrome", "url": url})
    assert not opened.get("isError"), "MCP failed to open the counter"
    tab_id = grouped_structured_result(opened)["tab"]["tab_id"]
    target = {"target": "user_chrome", "tab_id": tab_id}
    observe = {"surface": "browser", **target}
    initial = client.tools_call(6, "observe", observe)
    assert not initial.get("isError"), "MCP failed to observe the counter"
    shot = grouped_structured_result(initial)
    assert shot["tab_id"] == tab_id and shot["coverage"]["semantics_complete"] is False
    snapshot = shot["semantic_snapshot"]
    assert "Counter 0" in snapshot["text"]
    (button,) = [
        e for e in snapshot["elements"] if e["role"] == "button" and e["name"] == "Increment"
    ]
    click = {**target, "operation": "click", "appshot_id": shot["appshot_id"], "ref": button["ref"]}
    assert not client.tools_call(7, "browser_input", click).get("isError"), "MCP click failed"
    replay = client.tools_call(8, "browser_input", click)
    assert replay.get("isError") and "AppShotRequired" in json.dumps(replay)
    after = client.tools_call(9, "observe", observe)
    assert not after.get("isError")
    shot = grouped_structured_result(after)
    assert "Counter 1" in shot["semantic_snapshot"]["text"]
    if url.endswith("/counter"):
        (field,) = [e for e in shot["semantic_snapshot"]["elements"] if e["name"] == "Message"]
        typing = {
            **target,
            "operation": "type_text",
            "appshot_id": shot["appshot_id"],
            "ref": field["ref"],
            "text": "Q",
        }
        assert not client.tools_call(10, "browser_input", typing).get("isError"), "MCP type failed"
        replay = client.tools_call(11, "browser_input", typing)
        assert replay.get("isError") and "AppShotRequired" in json.dumps(replay)
        result = grouped_structured_result(client.tools_call(12, "observe", observe))
        events = "decoy message input message message Q untouched"
        assert events in result["semantic_snapshot"]["text"]
        wait_for(lambda: bool(Fixture.inputs), "input event")
        assert Fixture.inputs == ["/typed/" + events.replace(" ", "/")]
        print("PASS ref type focused Message before one input, decoy unchanged", flush=True)
    return tab_id


def stop_service(endpoint: Path, pid: int) -> None:
    # Verify both the process image and kernel peer before signalling. Repeated
    # connections can keep an old service busy while it drains.
    image = executable(pid)
    for _ in range(2):
        try:
            assert service_pid(endpoint) == pid and executable(pid) == image
        except (FileNotFoundError, ConnectionRefusedError):
            return
        os.kill(pid, signal.SIGTERM)
        for _ in range(50):
            if not endpoint.exists():
                return
            time.sleep(0.1)
    try:
        service_pid(endpoint)
    except (FileNotFoundError, ConnectionRefusedError):
        return
    raise AssertionError("Guest service did not stop")


@contextmanager
def closing_server() -> Iterator[ThreadingHTTPServer]:
    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        threading.Thread(
            target=server.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True
        ).start()
        try:
            yield server
        finally:
            server.shutdown()
