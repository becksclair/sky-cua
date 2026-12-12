#!/usr/bin/env python3
"""Synthetic stdio Browse peer. Never reads a browser profile or opens the network."""

import json
import sys
import time
from pathlib import Path

root = Path(__file__).parent
state = json.loads((root / "state").read_text())
profile = {
    "id": "test",
    "name": "Fixture",
    "version": "0.4.0",
    "connected": True,
    "driver": "cdp-extension",
    "transport": "extension",
}
if sys.argv[1:] == ["pair", "--list"]:
    invalid = state.get("invalid")
    for slug, key in [
        ("team", "f9c7cd53-04f8-4ebb-ae2d-de02f50532b2"),
        ("test", state.get("pair", "943e354e-5a28-4aeb-98e9-049605ab9302")),
    ]:
        if invalid == "missing" and slug == "test":
            break
        for _ in range(2 if invalid == "duplicate" else 1):
            name = "Test" if invalid == "alias" and slug == "team" else "Fixture"
            if invalid == "pending" and slug == "team":
                print("(not connected yet)")
            else:
                print(slug + "  " + name)
            print("  profile    " + key)
            print("  paired     yesterday")
            if invalid != "truncated":
                print("  last seen  today")
            if state.get("spaced"):
                print()
    if state.get("legacy"):
        print("\nThe shared pairing code of an earlier version is still accepted.")
    sys.exit(0)

tools = [
    "status",
    "tabs",
    "snapshot",
    "screenshot",
    "click",
    "execute",
    "type",
    "press",
    "navigate",
    "handoff",
]
previous = None
for line in sys.stdin:
    message = json.loads(line)
    if "id" not in message:
        continue
    params = message["params"]
    if message["method"] == "initialize":
        assert sys.argv[1:] == ["mcp", "--tools", "all"]
        result = {"serverInfo": {"name": "browse", "version": "0.4.0"}}
    elif message["method"] == "tools/list":
        inputs = {
            "click": ["tab", "selector", "button", "clickCount", "modifiers", "force", "timeout"],
            "execute": ["tab", "code", "timeoutMs"],
        }
        result = {
            "tools": [
                {
                    "name": t,
                    "inputSchema": {
                        "properties": {
                            key: {"type": "string"}
                            for key in inputs.get(t, [])
                            if key != state.get("missing")
                        }
                    },
                }
                for t in tools
                if t != state.get("disabled")
            ]
        }
    else:
        tool, args = params["name"], params["arguments"]
        if state.get("trace_inputs") and tool in ("click", "type"):
            with (root / "inputs").open("a") as log:
                print(json.dumps([previous, tool, args]), file=log)
        previous = (tool, args)
        with (root / "calls").open("a") as log:
            print(tool, file=log)
            if tool == "tabs":
                print("tabs." + args["action"], file=log)
        tabs = state["tabs"]
        if tool == "status":
            if state.pop("lose_status", False):
                (root / "state").write_text(json.dumps(state))
                sys.exit(0)
            profile["name"] = state.get("profile", "Fixture")
            value = {
                "extension": {
                    "connected": True,
                    "protocolCompatible": state.get("compatible", True),
                    "browsers": [{**profile, **link} for link in state.get("links", [{}])],
                },
                "relay": {"instanceId": state["relay"], "version": "0.4.0"},
                "tabs": tabs,
            }
        elif tool == "tabs" and args["action"] == "list":
            if state.pop("lose_list", False):
                if state.pop("restart", False):
                    state["relay"] = "restarted"
                tabs[-1].update(state.get("replacement", {}))
                (root / "state").write_text(json.dumps(state))
                sys.exit(0)
            value = {"tabs": [{k: v for k, v in tab.items() if k != "targetId"} for tab in tabs]}
        elif tool == "tabs" and args["action"] == "new":
            assert args["browser"] in ("test", "team")
            value = {
                "browser": args["browser"],
                "id": args["id"],
                "tab": len(tabs) + 1,
                "lent": False,
                "url": args["url"],
            }
            # The relay reports targetId on status, not in the creation reply.
            tabs.append({**value, "targetId": chr(ord("A") + len(tabs))})
            if state.pop("lose_status_after_new", False):
                state["lose_status"] = True
            (root / "state").write_text(json.dumps(state))
            if state.get("lose_new"):
                sys.exit(0)
        elif tool == "tabs" and args["action"] == "close":
            tab = next(t for t in tabs if args["tab"] == t.get("id", t["tab"]))
            tabs.remove(tab)
            value = {"released" if tab["lent"] else "closed": [tab["tab"]]}
            (root / "state").write_text(json.dumps(state))
            if state.get("lose_close"):
                sys.exit(0)
        elif tool == "snapshot":
            value = '- button "Increment" [ref=e1]\n' + state.get("body", "")
        elif tool == "execute" or (tool == "click" and "selector" in args):
            tab = next(t for t in tabs if args["tab"] == t.get("id", t["tab"]))
            matches = state.get("matches", 1)
            if tool == "execute":
                code = args["code"]
                selector = json.loads(
                    code.removeprefix("return await page.locator(").removesuffix(").count()")
                )
                value = state.get("count_reply", f"tab: {tab['tab']}\n\n{matches}\n\nPage: 123")
            else:
                if state.get("disconnect"):
                    sys.exit(0)
                selector = args["selector"]
                assert not {"ref", "x", "y"} & args.keys()
                value = {"clicked": selector}
            assert selector == state["selector"]
        elif tool == "click":
            assert args.get("ref") == "e1" or "x" in args
            if state.get("disconnect"):
                sys.exit(0)
            if state.get("pause"):
                time.sleep(20)
            value = {"outcome": "ok"}
        elif tool == "screenshot":
            value = None
        else:
            assert tool in tools
            value = {"outcome": "continued"}
        if state.get("hold") == tool and (tool != "tabs" or args["action"] == "new"):
            (root / "held").touch()
            for _ in range(500):
                if (root / "released").exists():
                    break
                time.sleep(0.01)
        content = {"type": "text", "text": value if isinstance(value, str) else json.dumps(value)}
        if tool == "screenshot":
            content = {
                "type": "image",
                "mimeType": "image/png",
                "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=",
            }
        result = {"content": [content]}
        if tool == "click" and "selector" in args and matches != 1:
            reason = (
                "No element matches selector X"
                if matches == 0
                else (f"Selector X matches {matches} elements; it must match one. PRIVATE")
            )
            result = {"isError": True, "content": [{"type": "text", "text": reason}]}
        if tool in ("navigate", "click") and state.get("site_denied"):
            result = {
                "isError": True,
                "content": [
                    {"type": "text", "text": "browse blocked Page.navigate: site restricted"}
                ],
            }
        if tool == "handoff" and state.get("timeout"):
            result = {
                "isError": True,
                "content": [{"type": "text", "text": '{"outcome":"timeout"}'}],
            }
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
