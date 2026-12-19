"""Verify macOS TCC grant continuity across same-identity signed A -> B upgrades.

Guest-only suite (run through `sky-box test`). Exercises:
  - `pre-consent`: install Build A (signed), verify non-prompting TCC denial and zero input.
  - `verify-a`: after granting Accessibility + Screen Recording to Build A, verify both
    CLI-first and MCP-first startup, actual service peer, 8/8 doctor checks, usable
    screenshot, and exactly one fixture change per order.
  - `upgrade-a-to-b`: upgrade in-place from Build A to Build B (distinct binary hash and
    CDHash, identical bundle ID / Team ID / designated requirement) without touching
    System Settings; verify all 3 effective TCC grants persist across automatic restart
    and both client orders, plus negative controls against ad-hoc downgrade, spoofed
    bundle ID, different signing identity, tampered bundle launch, and foreign socket peer.
  - `check-grants`: verify truthful non-prompting diagnostics, zero input on denial, and
    recovery across individual permission revocations and re-grants.
"""

from __future__ import annotations

import hashlib
import json
import plistlib
import shutil
import socket
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
from contextlib import closing, suppress
from pathlib import Path
from typing import Any

from _mcp_stdio import McpClient
from _plugin_bundle import (
    DARWIN_APP,
    DARWIN_ARM64,
    DARWIN_ID,
    DARWIN_LOCAL_ID,
    DARWIN_SERVICE,
    darwin_signing_details,
    validate_darwin_runtime,
)
from live_desktop_smoke import appshot_action_fences, grouped_structured_result
from macos_qa.app_launch import (
    INSTALL,
    LAUNCHER,
    RUNTIME,
    SERVICE,
    environment,
    executable,
    restart_service,
    service_pid,
    window_rows,
)
from macos_qa.cua import readback
from macos_qa.packaging import (
    cleanup_service,
    tcc_trace,
    verify_denied,
    verify_preflights,
)
from macos_qa.probes import BUILD, CONTROL, EVIDENCE, bring_forward, fixture

Payload = dict[str, Any]
PACKAGE = f"sky-cua-{DARWIN_ARM64}"


def _installed_service_hash() -> str:
    return hashlib.sha256(SERVICE.read_bytes()).hexdigest()


def _installed_signing() -> dict[str, Any]:
    return darwin_signing_details(INSTALL / "bin/runtimes" / DARWIN_ARM64 / DARWIN_APP)


def _sanitized_signing(details: dict[str, Any]) -> dict[str, Any]:
    """Return signing facts safe to include in QA evidence (no email or private material)."""
    return {
        "bundle_id": details["bundle_id"],
        "signing_class": details["signing_class"],
        "has_team_id": bool(details["team_id"]),
        "cdhash": details["cdhash"],
        "has_cdhash_in_dr": "cdhash" in (details["designated_requirement"] or "").lower(),
        "dr_sha256": hashlib.sha256(
            (details["designated_requirement"] or "").encode("utf-8")
        ).hexdigest(),
    }


def _extract_archive(archive_path: Path, destination: Path) -> Path:
    destination.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive_path) as archive:
        archive.extractall(destination, filter="data")
    return destination / PACKAGE


def _run_installer(
    payload: Path, *, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    run_env = environment() if env is None else env
    return subprocess.run(
        [sys.executable, "-B", str(payload / "install.py"), "install"],
        cwd=payload.parent,
        env=run_env,
        capture_output=True,
        text=True,
        timeout=60,
    )


def _cli_doctor(env: dict[str, str]) -> Payload:
    output = subprocess.check_output(
        [str(LAUNCHER), "doctor"],
        cwd=RUNTIME,
        env=env,
        text=True,
        timeout=30,
    )
    return json.loads(output)


def _doctor_grants(report: Payload) -> dict[str, bool]:
    checks = {item["name"]: bool(item["ok"]) for item in report["checks"]}
    return {
        "accessibility": checks["accessibility_permission"],
        "screen_capture": checks["screen_capture_permission"],
        "post_event": checks["post_event_permission"],
    }


def _assert_all_checks_ok(report: Payload) -> None:
    failed = [
        item for item in report["checks"] if not item["ok"] and item["name"] != "opencode_browse"
    ]
    assert not failed, f"doctor checks failed: {failed}"
    for key in ("can_build_accessibility_tree", "can_capture_screen", "can_send_input"):
        assert report["readiness"][key] is True, report["readiness"]


def _repl_window_id(pid: int) -> str:
    rows = [
        json.loads(line)
        for line in (EVIDENCE / "Repl.log").read_text().splitlines()
        if '"created"' in line
    ]
    windows = {row["created"]: row["window"] for row in rows if row.get("pid") in (None, pid)}
    assert set(windows) == {"Repl", "Sibling"}, windows
    assert set(windows.values()) == {w["id"] for w in window_rows(pid)}, windows
    return str(windows["Repl"])


def _exercise_order(order: str) -> Payload:
    """Exercise CLI-first or MCP-first startup, peer reuse, screenshot, and 1 fixture change."""
    assert order in ("cli-first", "mcp-first")
    env = environment()
    restart_service()

    if order == "cli-first":
        cli_report = _cli_doctor(env)
        _assert_all_checks_ok(cli_report)
        peer_first = service_pid()
        assert executable(peer_first) == str(SERVICE)
        with closing(
            McpClient([str(LAUNCHER), "mcp"], cwd=RUNTIME, base_env=env, gate_deploy=False)
        ) as client:
            client.initialize()
            mcp_report = grouped_structured_result(client.tools_call(2, "doctor", {}))
            _assert_all_checks_ok(mcp_report)
            assert service_pid() == peer_first, "MCP client did not reuse CLI-started service"
            shot_sha, count_after = _observe_and_press_once(client)
            assert service_pid() == peer_first
    else:
        with closing(
            McpClient([str(LAUNCHER), "mcp"], cwd=RUNTIME, base_env=env, gate_deploy=False)
        ) as client:
            client.initialize()
            mcp_report = grouped_structured_result(client.tools_call(2, "doctor", {}))
            _assert_all_checks_ok(mcp_report)
            peer_first = service_pid()
            assert executable(peer_first) == str(SERVICE)
            cli_report = _cli_doctor(env)
            _assert_all_checks_ok(cli_report)
            assert service_pid() == peer_first, "CLI did not reuse MCP-started service"
            shot_sha, count_after = _observe_and_press_once(client)
            assert service_pid() == peer_first

    return {
        "order": order,
        "service_pid": peer_first,
        "doctor_checks_passed": len(cli_report["checks"]),
        "grants": _doctor_grants(cli_report),
        "screenshot_sha256": shot_sha,
        "fixture_count_after": count_after,
    }


def _observe_and_press_once(client: McpClient) -> tuple[str, int]:
    with fixture("Repl") as pid:
        bring_forward("Repl", pid)
        window = _repl_window_id(pid)
        readback(0)
        observed = client.tools_call(3, "observe", {"surface": "desktop", "window_id": window})
        assert not observed.get("isError"), observed
        shot = grouped_structured_result(observed)
        assert shot["window_id"] == window and shot["image"]["sha256"], shot
        pressed = client.tools_call(
            4,
            "desktop_keyboard",
            {"operation": "press_key", "key": "k", **appshot_action_fences(shot)},
        )
        assert not pressed.get("isError"), pressed
        time.sleep(0.5)
        readback(1)
        return str(shot["image"]["sha256"]), 1


def _refresh_release_hashes(payload: Path) -> None:
    """Recompute RELEASE.json desktop hashes for synthetic negative-control payloads."""
    manifest = json.loads((payload / "RELEASE.json").read_text())
    for relative in list(manifest["sha256"]):
        path = payload / relative
        manifest["sha256"][relative] = hashlib.sha256(path.read_bytes()).hexdigest()
    (payload / "RELEASE.json").write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n")


def _run_negative_controls(payload_b: Path, installed_b_sha: str, running_pid: int) -> Payload:
    """Verify invalid, ad-hoc, and foreign-identity upgrades and peers are rejected."""
    results: Payload = {}

    # 1. Ad-hoc .local downgrade attempt against signed Build B must fail cleanly.
    adhoc_local = CONTROL / "neg-adhoc-local"
    shutil.copytree(payload_b, adhoc_local)
    local_app = adhoc_local / "bin/runtimes" / DARWIN_ARM64 / DARWIN_APP
    plist_path = local_app / "Contents/Info.plist"
    info = plistlib.loads(plist_path.read_bytes())
    info["CFBundleIdentifier"] = DARWIN_LOCAL_ID
    plist_path.write_bytes(plistlib.dumps(info))
    subprocess.run(
        [
            "/usr/bin/codesign",
            "--force",
            "--sign",
            "-",
            "--options",
            "runtime",
            "--timestamp=none",
            str(local_app),
        ],
        check=True,
        capture_output=True,
    )
    _refresh_release_hashes(adhoc_local)
    res_local = _run_installer(adhoc_local)
    assert res_local.returncode != 0, "ad-hoc .local downgrade unexpectedly succeeded"
    assert "refusing to replace signed sky-cua service" in res_local.stderr, res_local.stderr
    assert _installed_service_hash() == installed_b_sha
    assert service_pid() == running_pid
    results["adhoc_local_downgrade_rejected"] = True

    # 2. Ad-hoc signature claiming persistent DARWIN_ID must be rejected.
    adhoc_spoof = CONTROL / "neg-adhoc-spoof"
    shutil.copytree(payload_b, adhoc_spoof)
    spoof_app = adhoc_spoof / "bin/runtimes" / DARWIN_ARM64 / DARWIN_APP
    subprocess.run(
        [
            "/usr/bin/codesign",
            "--force",
            "--sign",
            "-",
            "--options",
            "runtime",
            "--timestamp=none",
            str(spoof_app),
        ],
        check=True,
        capture_output=True,
    )
    _refresh_release_hashes(adhoc_spoof)
    res_spoof = _run_installer(adhoc_spoof)
    assert res_spoof.returncode != 0, "ad-hoc spoof of DARWIN_ID unexpectedly succeeded"
    assert "codesign" in res_spoof.stderr or "code requirement" in res_spoof.stderr, (
        res_spoof.stderr
    )
    assert _installed_service_hash() == installed_b_sha
    assert service_pid() == running_pid
    results["adhoc_spoof_rejected"] = True

    # 3. Different signing identity (ephemeral self-signed code-signing cert in guest temp keychain).
    other_id_dir = CONTROL / "neg-other-cert"
    shutil.copytree(payload_b, other_id_dir)
    other_app = other_id_dir / "bin/runtimes" / DARWIN_ARM64 / DARWIN_APP
    with tempfile.TemporaryDirectory(dir="/tmp") as cert_dir:
        cert_root = Path(cert_dir).resolve()
        keychain = cert_root / "other.keychain-db"
        key_pem = cert_root / "other.key"
        crt_pem = cert_root / "other.crt"
        p12_file = cert_root / "other.p12"
        ext_cfg = cert_root / "ext.cnf"
        ext_cfg.write_text(
            "[req]\ndistinguished_name=dn\nx509_extensions=v3\nprompt=no\n"
            "[dn]\nCN=Sky CUA Foreign QA Signer\n"
            "[v3]\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\n"
            "extendedKeyUsage=critical,codeSigning\n"
        )
        subprocess.run(
            [
                "/usr/bin/openssl",
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                str(key_pem),
                "-out",
                str(crt_pem),
                "-days",
                "1",
                "-config",
                str(ext_cfg),
            ],
            check=True,
            capture_output=True,
        )
        cert_sha1 = (
            subprocess.check_output(
                [
                    "/usr/bin/openssl",
                    "x509",
                    "-in",
                    str(crt_pem),
                    "-noout",
                    "-fingerprint",
                    "-sha1",
                ],
                text=True,
            )
            .split("=")[1]
            .replace(":", "")
            .strip()
        )
        subprocess.run(
            [
                "/usr/bin/openssl",
                "pkcs12",
                "-export",
                "-out",
                str(p12_file),
                "-inkey",
                str(key_pem),
                "-in",
                str(crt_pem),
                "-passout",
                "pass:qa-temp",
            ],
            check=True,
            capture_output=True,
        )
        subprocess.run(
            ["/usr/bin/security", "create-keychain", "-p", "qa-temp", str(keychain)],
            check=True,
            capture_output=True,
        )
        subprocess.run(
            ["/usr/bin/security", "unlock-keychain", "-p", "qa-temp", str(keychain)],
            check=True,
            capture_output=True,
        )
        subprocess.run(
            [
                "/usr/bin/security",
                "import",
                str(p12_file),
                "-k",
                str(keychain),
                "-f",
                "pkcs12",
                "-P",
                "qa-temp",
                "-T",
                "/usr/bin/codesign",
            ],
            check=True,
            capture_output=True,
        )
        subprocess.run(
            [
                "/usr/bin/security",
                "set-key-partition-list",
                "-S",
                "apple-tool:,apple:,codesign:",
                "-s",
                "-k",
                "qa-temp",
                str(keychain),
            ],
            check=True,
            capture_output=True,
        )
        previous_keychains = [
            line.strip().strip('"')
            for line in subprocess.check_output(
                ["/usr/bin/security", "list-keychains", "-d", "user"], text=True
            ).splitlines()
            if line.strip()
        ]
        # Trust the ephemeral cert in the disposable guest's System keychain so
        # codesign produces a valid non-Apple signature; the installer must still
        # reject it because it is neither Apple-anchored nor matching Build B's DR.
        subprocess.run(
            [
                "/usr/bin/sudo",
                "-n",
                "/usr/bin/security",
                "add-trusted-cert",
                "-d",
                "-r",
                "trustRoot",
                "-p",
                "codeSign",
                "-k",
                "/Library/Keychains/System.keychain",
                str(crt_pem),
            ],
            check=True,
            capture_output=True,
        )
        try:
            subprocess.run(
                [
                    "/usr/bin/security",
                    "list-keychains",
                    "-d",
                    "user",
                    "-s",
                    str(keychain),
                    *previous_keychains,
                ],
                check=True,
                capture_output=True,
            )
            subprocess.run(
                [
                    "/usr/bin/codesign",
                    "--force",
                    "--keychain",
                    str(keychain),
                    "--sign",
                    cert_sha1,
                    "--timestamp=none",
                    str(other_app),
                ],
                check=True,
                capture_output=True,
            )
            _refresh_release_hashes(other_id_dir)
            res_other = _run_installer(other_id_dir)
        finally:
            if previous_keychains:
                subprocess.run(
                    [
                        "/usr/bin/security",
                        "list-keychains",
                        "-d",
                        "user",
                        "-s",
                        *previous_keychains,
                    ],
                    check=False,
                    capture_output=True,
                )
            subprocess.run(
                [
                    "/usr/bin/sudo",
                    "-n",
                    "/usr/bin/security",
                    "delete-certificate",
                    "-Z",
                    cert_sha1,
                    "/Library/Keychains/System.keychain",
                ],
                check=False,
                capture_output=True,
            )
    assert res_other.returncode != 0, "foreign signing cert unexpectedly succeeded"
    assert (
        "codesign" in res_other.stderr
        or "code requirement" in res_other.stderr
        or "different signing identity" in res_other.stderr
    ), res_other.stderr
    assert _installed_service_hash() == installed_b_sha
    assert service_pid() == running_pid
    results["foreign_cert_upgrade_rejected"] = True

    # 4. Runtime client refuses to launch an ad-hoc-spoofed bundle claiming DARWIN_ID.
    bad_socket = CONTROL / "bad-bundle.sock"
    spoof_launch = subprocess.run(
        [str(LAUNCHER), "doctor"],
        cwd=RUNTIME,
        env={
            **environment(),
            "SKY_CUA_SERVICE_SOCKET_PATH": str(bad_socket),
            "SKY_CUA_SERVICE_PATH": str(spoof_app / "Contents/MacOS/sky-cua-service"),
        },
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert spoof_launch.returncode != 0
    assert "could not verify" in spoof_launch.stderr, spoof_launch.stderr
    assert "reinstall Sky CUA Service" in spoof_launch.stderr, spoof_launch.stderr
    results["runtime_tampered_bundle_launch_rejected"] = True

    # 5. Runtime client refuses a foreign socket peer and sends zero bytes.
    foreign_socket = CONTROL / "foreign-peer.sock"
    received: list[bytes] = []

    def accept_once() -> None:
        with socket.socket(socket.AF_UNIX) as server:
            server.bind(str(foreign_socket))
            server.listen(1)
            server.settimeout(10)
            conn, _ = server.accept()
            with conn:
                conn.settimeout(2)
                received.append(conn.recv(4096))

    listener = threading.Thread(target=accept_once, daemon=True)
    listener.start()
    deadline = time.monotonic() + 5
    while not foreign_socket.exists() and time.monotonic() < deadline:
        time.sleep(0.02)
    foreign_call = subprocess.run(
        [str(LAUNCHER), "doctor"],
        cwd=RUNTIME,
        env={**environment(), "SKY_CUA_SERVICE_SOCKET_PATH": str(foreign_socket)},
        capture_output=True,
        text=True,
        timeout=30,
    )
    listener.join(timeout=5)
    assert foreign_call.returncode != 0
    assert "Cannot verify Sky CUA Service" in foreign_call.stderr, foreign_call.stderr
    assert received == [b""], f"client sent bytes to unverified foreign peer: {received!r}"
    results["runtime_foreign_peer_rejected"] = True

    return results


def phase_pre_consent() -> None:
    """Install Build A cleanly and verify non-prompting TCC denial and zero input."""
    restart_service()
    if INSTALL.exists():
        shutil.rmtree(INSTALL)
    payload_a = _extract_archive(BUILD / f"{PACKAGE}.tar.gz", CONTROL / "build-a")
    installed = _run_installer(payload_a)
    assert installed.returncode == 0, installed.stderr
    validate_darwin_runtime(INSTALL / "bin/runtimes" / DARWIN_ARM64)

    signing_a = _installed_signing()
    assert signing_a["bundle_id"] == DARWIN_ID, signing_a
    assert signing_a["signing_class"] in ("developer-id", "apple-development"), signing_a
    assert signing_a["team_id"], signing_a
    assert "cdhash" not in (signing_a["designated_requirement"] or "").lower(), signing_a

    env = environment()
    attribution = CONTROL / "pre-consent-tcc.log"
    try:
        with tcc_trace(attribution):
            cli_report = _cli_doctor(env)
            peer = service_pid()
            assert executable(peer) == str(SERVICE)
            verify_denied(cli_report, DARWIN_ID)
            with closing(
                McpClient([str(LAUNCHER), "mcp"], cwd=RUNTIME, base_env=env, gate_deploy=False)
            ) as client:
                client.initialize()
                mcp_report = grouped_structured_result(client.tools_call(2, "doctor", {}))
                assert service_pid() == peer
                verify_denied(mcp_report, DARWIN_ID)
        verify_preflights(attribution.read_text(), peer, DARWIN_ID)

        with closing(
            McpClient([str(LAUNCHER), "mcp"], cwd=RUNTIME, base_env=env, gate_deploy=False)
        ) as client:
            client.initialize()
            assert service_pid() == peer
            with fixture("Repl") as pid:
                bring_forward("Repl", pid)
                window = _repl_window_id(pid)
                readback(0)
                observed = client.tools_call(
                    3, "observe", {"surface": "desktop", "window_id": window}
                )
                assert observed.get("isError") and "PermissionRequired" in json.dumps(observed)
                time.sleep(0.3)
                readback(0)
    finally:
        cleanup_service(RUNTIME / "service.sock", SERVICE)

    record = {
        "phase": "pre-consent",
        "service_sha256": _installed_service_hash(),
        "signing": _sanitized_signing(signing_a),
        "peer_pid": peer,
        "denied_grants": _doctor_grants(cli_report),
    }
    (EVIDENCE / "continuity-pre-consent.json").write_text(json.dumps(record, indent=2))
    print("PASS pre-consent", json.dumps(record), flush=True)


def phase_verify_a() -> None:
    """Verify Build A after TCC grants from both CLI-first and MCP-first client orders."""
    validate_darwin_runtime(INSTALL / "bin/runtimes" / DARWIN_ARM64)
    signing_a = _installed_signing()
    assert signing_a["bundle_id"] == DARWIN_ID, signing_a
    cli_first = _exercise_order("cli-first")
    mcp_first = _exercise_order("mcp-first")
    assert cli_first["service_pid"] != mcp_first["service_pid"]
    # Leave Build A running so upgrade-a-to-b also proves automatic stale-daemon replacement.
    running_pid = service_pid()
    assert running_pid == mcp_first["service_pid"]
    record = {
        "phase": "verify-a",
        "service_sha256": _installed_service_hash(),
        "signing": _sanitized_signing(signing_a),
        "cli_first": cli_first,
        "mcp_first": mcp_first,
        "left_running_pid": running_pid,
    }
    (EVIDENCE / "continuity-a.json").write_text(json.dumps(record, indent=2))
    print("PASS verify-a", json.dumps(record), flush=True)


def phase_upgrade_a_to_b() -> None:
    """Upgrade in-place A -> B without touching System Settings and prove TCC continuity."""
    signing_a = _installed_signing()
    sha_a = _installed_service_hash()
    pid_a_before = None
    with suppress(FileNotFoundError, ConnectionRefusedError):
        pid_a_before = service_pid()

    upgrade_archive = BUILD / "upgrade-b.tar.gz"
    assert upgrade_archive.is_file(), f"missing Build B archive at {upgrade_archive}"
    payload_b = _extract_archive(upgrade_archive, CONTROL / "build-b")
    signing_b_staged = darwin_signing_details(
        payload_b / "bin/runtimes" / DARWIN_ARM64 / DARWIN_APP
    )
    sha_b_staged = hashlib.sha256(
        (payload_b / "bin/runtimes" / DARWIN_ARM64 / DARWIN_SERVICE).read_bytes()
    ).hexdigest()

    assert sha_b_staged != sha_a, "Build B must have a distinct service binary SHA-256"
    assert signing_b_staged["cdhash"] != signing_a["cdhash"], "Build B must have a distinct CDHash"
    assert signing_b_staged["bundle_id"] == signing_a["bundle_id"] == DARWIN_ID
    assert signing_b_staged["team_id"] == signing_a["team_id"]
    assert signing_b_staged["designated_requirement"] == signing_a["designated_requirement"], (
        "Build A and Build B must share an identical designated requirement"
    )

    # Normal in-place upgrade without altering any TCC grants.
    installed = _run_installer(payload_b)
    assert installed.returncode == 0, installed.stderr
    validate_darwin_runtime(INSTALL / "bin/runtimes" / DARWIN_ARM64)
    assert _installed_service_hash() == sha_b_staged

    env = environment()
    # First doctor call automatically replaces stale Build A daemon if it was running.
    auto_report = _cli_doctor(env)
    _assert_all_checks_ok(auto_report)
    auto_pid = service_pid()
    assert executable(auto_pid) == str(SERVICE)
    if pid_a_before is not None:
        assert auto_pid != pid_a_before, "stale Build A daemon was not replaced after upgrade"

    # Verify both client orders after fresh restart with Build B, still untouched System Settings.
    cli_first = _exercise_order("cli-first")
    mcp_first = _exercise_order("mcp-first")
    assert cli_first["service_pid"] != mcp_first["service_pid"]

    # Negative controls while Build B is installed and serving.
    negatives = _run_negative_controls(payload_b, sha_b_staged, mcp_first["service_pid"])

    # Confirm Build B still has all 3 effective grants after rejected upgrade attempts.
    post_neg_report = _cli_doctor(env)
    _assert_all_checks_ok(post_neg_report)

    record = {
        "phase": "upgrade-a-to-b",
        "build_a": {"service_sha256": sha_a, "signing": _sanitized_signing(signing_a)},
        "build_b": {
            "service_sha256": sha_b_staged,
            "signing": _sanitized_signing(signing_b_staged),
        },
        "automatic_stale_replacement": {
            "pid_before": pid_a_before,
            "pid_after": auto_pid,
            "grants_persisted": _doctor_grants(auto_report),
        },
        "cli_first": cli_first,
        "mcp_first": mcp_first,
        "negative_controls": negatives,
    }
    (EVIDENCE / "continuity-upgrade.json").write_text(json.dumps(record, indent=2))
    print("PASS upgrade-a-to-b", json.dumps(record), flush=True)


def phase_check_grants(expect_screen: bool, expect_accessibility: bool) -> None:
    """Verify exact individual grant state, non-prompting preflights, and zero input on denial."""
    restart_service()
    env = environment()
    attribution = CONTROL / f"grants-s{int(expect_screen)}-a{int(expect_accessibility)}.log"
    try:
        with tcc_trace(attribution):
            report = _cli_doctor(env)
            peer = service_pid()
            assert executable(peer) == str(SERVICE)
            grants = _doctor_grants(report)
            assert grants["screen_capture"] is expect_screen, (grants, expect_screen)
            assert grants["accessibility"] is expect_accessibility, (grants, expect_accessibility)
            assert grants["post_event"] is expect_accessibility, (grants, expect_accessibility)

            with closing(
                McpClient([str(LAUNCHER), "mcp"], cwd=RUNTIME, base_env=env, gate_deploy=False)
            ) as client:
                client.initialize()
                mcp_report = grouped_structured_result(client.tools_call(2, "doctor", {}))
                assert _doctor_grants(mcp_report) == grants
                assert service_pid() == peer
        verify_preflights(attribution.read_text(), peer, DARWIN_ID)

        with closing(
            McpClient([str(LAUNCHER), "mcp"], cwd=RUNTIME, base_env=env, gate_deploy=False)
        ) as client:
            client.initialize()
            assert service_pid() == peer
            with fixture("Repl") as pid:
                bring_forward("Repl", pid)
                window = _repl_window_id(pid)
                readback(0)
                observed = client.tools_call(
                    3, "observe", {"surface": "desktop", "window_id": window}
                )
                if not expect_screen:
                    assert observed.get("isError") and "PermissionRequired" in json.dumps(
                        observed
                    ), observed
                    time.sleep(0.3)
                    readback(0)
                else:
                    assert not observed.get("isError"), observed
                    shot = grouped_structured_result(observed)
                    assert shot["window_id"] == window and shot["image"]["sha256"]
                    pressed = client.tools_call(
                        4,
                        "desktop_keyboard",
                        {
                            "operation": "press_key",
                            "key": "k",
                            **appshot_action_fences(shot),
                        },
                    )
                    time.sleep(0.5)
                    if not expect_accessibility:
                        assert pressed.get("isError") and "PermissionRequired" in json.dumps(
                            pressed
                        ), pressed
                        readback(0)
                    else:
                        assert not pressed.get("isError"), pressed
                        readback(1)
    finally:
        cleanup_service(RUNTIME / "service.sock", SERVICE)

    record = {
        "phase": "check-grants",
        "expected": {
            "screen_capture": expect_screen,
            "accessibility": expect_accessibility,
            "post_event": expect_accessibility,
        },
        "observed": grants,
        "peer_pid": peer,
        "service_sha256": _installed_service_hash(),
    }
    label = f"continuity-grants-s{int(expect_screen)}-a{int(expect_accessibility)}.json"
    (EVIDENCE / label).write_text(json.dumps(record, indent=2))
    print(f"PASS check-grants ({label})", json.dumps(record), flush=True)


def run_upgrade_continuity(phase: str) -> None:
    if phase == "pre-consent":
        phase_pre_consent()
    elif phase == "verify-a":
        phase_verify_a()
    elif phase == "upgrade-a-to-b":
        phase_upgrade_a_to_b()
    elif phase == "grants-screen-only":
        phase_check_grants(expect_screen=True, expect_accessibility=False)
    elif phase == "grants-accessibility-only":
        phase_check_grants(expect_screen=False, expect_accessibility=True)
    elif phase == "grants-all":
        phase_check_grants(expect_screen=True, expect_accessibility=True)
    else:
        raise ValueError(f"unknown upgrade-continuity phase: {phase!r}")
