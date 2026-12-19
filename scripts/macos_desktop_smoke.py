"""Run macOS desktop probes in the disposable Sky Box guest only."""

from __future__ import annotations

import argparse
import json
import os
import platform
import re
import shutil
import sys
import time
import traceback
from functools import cache
from pathlib import Path
from typing import Any

from macos_qa.delivery import run_delivery
from macos_qa.dialogs import recycled_row, run_dialogs
from macos_qa.menu import run_menu
from macos_qa.observation import observation
from macos_qa.overlay import stacking
from macos_qa.probes import (
    CONTROL,
    EVIDENCE,
    ROOT,
    Results,
    bring_forward,
    fixture,
    probe,
    probes,
    sampler_tracks_changes,
)
from macos_qa.scroll import run_scroll

SUITES = (
    "browse",
    "packaging",
    "upgrade",
    "upgrade-denied",
    "upgrade-continuity",
    "presence",
    "preflight",
    "dialogs",
    "dialogs-installed",
    "display-recovery",
    "probes",
    "sampler",
    "preview",
    "preview-regions",
    "native",
    "appshot",
    "appshot-fence",
    "ax-revisions",
    "compact-context",
    "observation",
    "signed-observation",
    "engines",
    "gestures",
    "native-timing",
    "cross-drag",
    "background_only",
    "background_editor",
    "background_typing",
    "background_web",
    "background_pointer",
    "webkit_foreground",
    "chromium",
    "electron",
    "effects",
    "checked-effects",
    "fast-actions",
    "sequence",
    "overlay",
    "guidance",
    "menu",
    "cold",
    "scroll",
    "shortcuts",
    "launch",
    "cua",
    "indexed",
    "cua-cancellation",
    "takeover",
    "operator",
    "operator-soak",
    "cua-denied",
    "cua-screen-only",
    "exclusion",
    "panel-recovery",
    "all",
)


@cache
def missing_grants() -> frozenset[str]:
    """The guest's grants cannot change during a run, so every suite shares one read."""
    output = probe("status_reads_without_prompting")
    status = dict(re.findall(r"(accessibility|screen_capture|post_event): (true|false)", output))
    assert len(status) == 3, output
    print(status, flush=True)
    return frozenset(key for key, value in status.items() if value == "false")


def parse(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "suites",
        nargs="*",
        metavar="suite",
        help="Suites to run in order, separated by spaces or commas. "
        f"Default: all. One of: {', '.join(SUITES)}",
    )
    parser.add_argument(
        "--steal-focus",
        action="store_true",
        help="Expect cua-screen-only to fail on a controlled focus change",
    )
    parser.add_argument(
        "--manual-lock", action="store_true", help="Wait for a human guest lock and unlock"
    )
    parser.add_argument(
        "--phase", action="append", help="Run only matching panel-recovery phases. Repeatable"
    )
    parser.add_argument("--block", type=int, default=0)
    parser.add_argument("--paired", action="store_true")
    parser.add_argument("--trace-stages", action="store_true")
    parser.add_argument("--repetitions", type=int, default=3)
    parser.add_argument(
        "--duration-seconds",
        type=int,
        default=None,
        help="Soak duration in seconds for operator-soak (default: 1800, min: 10)",
    )
    parser.add_argument(
        "--continuity-phase",
        choices=(
            "pre-consent",
            "verify-a",
            "upgrade-a-to-b",
            "grants-screen-only",
            "grants-accessibility-only",
            "grants-all",
        ),
        default=None,
        help="Phase to run for upgrade-continuity",
    )
    args = parser.parse_args(argv)

    # build.sh splits MACOS_QA_SUITE the same way, so one quoted list works for both.
    names = " ".join(args.suites).replace(",", " ").split()
    args.suites = list(dict.fromkeys(names)) or ["all"]
    for suite in args.suites:
        if suite not in SUITES:
            parser.error(f"unknown suite {suite!r} (choose from {', '.join(SUITES)})")
    if args.manual_lock and "display-recovery" not in args.suites:
        parser.error("--manual-lock requires display-recovery")
    if args.steal_focus and "cua-screen-only" not in args.suites:
        parser.error("--steal-focus requires cua-screen-only")
    if args.repetitions < 1 and "sequence" in args.suites:
        parser.error("sequence needs at least one warm repetition")
    if args.repetitions < 1 and "fast-actions" in args.suites:
        parser.error("fast-actions needs at least one timed repetition")
    if args.repetitions < 1 and "appshot-fence" in args.suites:
        parser.error("appshot-fence needs at least one warm repetition")
    if (args.repetitions < 1 or args.block < 0) and "effects" in args.suites:
        parser.error("effects needs a nonnegative block and at least one warm repetition")
    if args.continuity_phase is not None and "upgrade-continuity" not in args.suites:
        parser.error("--continuity-phase requires upgrade-continuity")
    if "upgrade-continuity" in args.suites and args.continuity_phase is None:
        parser.error("upgrade-continuity requires --continuity-phase")
    if args.duration_seconds is not None:
        if "operator-soak" not in args.suites:
            parser.error("--duration-seconds requires operator-soak")
        if args.duration_seconds < 10:
            parser.error("--duration-seconds must be at least 10")
    if args.phase:
        from macos_qa.panel_guest import select

        if "panel-recovery" not in args.suites:
            parser.error("--phase requires panel-recovery")
        try:
            select(args.phase)
        except ValueError as error:
            parser.error(str(error))
    return args


def main() -> None:
    run_id = os.environ.get("SKY_BOX_RUN_ID")
    if not (
        __debug__
        and os.environ.get("SKY_BOX") == "1"
        and ROOT.parent == Path("/Users/admin/sky-box")
        and run_id == ROOT.name
    ):
        sys.exit("Run this check through sky-box test, never on a personal desktop")
    args = parse()
    EVIDENCE.mkdir(mode=0o700)
    print(platform.platform(), sys.version, flush=True)
    if len(args.suites) == 1:
        run_suite(args.suites[0], args)
    elif failed := run_batch(args):
        sys.exit(f"Failed suites: {', '.join(failed)}")


def run_batch(args: argparse.Namespace) -> list[str]:
    """Run every suite even after a failure, each with its own CONTROL and evidence."""
    from macos_qa import background_only, presence

    results: dict[str, dict[str, Any]] = {}
    for suite in args.suites:
        # These modules collect rows for a whole process.
        background_only.report.results.clear()
        presence.steps.clear()
        print(f"== {suite}", flush=True)
        started = time.monotonic()
        status = "PASS"
        try:
            run_suite(suite, args)
        except SystemExit as stop:
            if stop.code:
                status = f"FAIL {stop.code}"
        except Exception as error:
            (EVIDENCE / "suite.error").write_text(traceback.format_exc())
            status = f"FAIL {str(error)[:300]}"
        results[suite] = {"status": status, "seconds": round(time.monotonic() - started, 3)}
        print(f"== {suite}: {status}", flush=True)
        file_evidence(suite, list(results)[:-1])
        (EVIDENCE / "suites.json").write_text(json.dumps(results, indent=2))
    return [suite for suite, result in results.items() if result["status"] != "PASS"]


def file_evidence(suite: str, earlier: list[str]) -> None:
    """Move what the suite wrote into a folder of its own, beside the earlier ones.

    Suites write fixed names such as results.json directly under EVIDENCE.
    """
    written = EVIDENCE.with_name("evidence-pending")
    EVIDENCE.rename(written)
    EVIDENCE.mkdir(mode=0o700)
    for name in earlier:
        (written / name).rename(EVIDENCE / name)
    (written / "suites.json").unlink(missing_ok=True)
    written.rename(EVIDENCE / suite)


def run_suite(suite: str, args: argparse.Namespace) -> None:
    if suite == "operator-soak":
        from macos_qa.operator_soak import resolve_duration_seconds, run_operator_soak
        from macos_qa.packaging import record_archive

        record_archive()
        duration = resolve_duration_seconds(args.duration_seconds)
        CONTROL.mkdir(mode=0o700)
        try:
            run_operator_soak(duration_seconds=duration)
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite == "native-timing":
        from macos_qa.timing import run_timing

        CONTROL.mkdir(mode=0o700)
        try:
            run_timing()
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite == "checked-effects":
        from macos_qa.checked_effects import run_checked
        from macos_qa.packaging import record_archive

        record_archive()
        CONTROL.mkdir(mode=0o700)
        try:
            run_checked(args.repetitions)
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite == "fast-actions":
        from macos_qa.fast_actions import run_fast_actions
        from macos_qa.packaging import record_archive

        record_archive()
        CONTROL.mkdir(mode=0o700)
        try:
            run_fast_actions(args.repetitions)
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite == "indexed":
        from macos_qa.indexed import run_indexed
        from macos_qa.packaging import record_archive

        record_archive()
        CONTROL.mkdir(mode=0o700)
        try:
            run_indexed()
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite == "cross-drag":
        from macos_qa.cross_drag import run_cross_drag
        from macos_qa.packaging import record_archive

        record_archive()
        CONTROL.mkdir(mode=0o700)
        try:
            run_cross_drag()
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite in (
        "background_only",
        "background_editor",
        "background_typing",
        "background_web",
        "background_pointer",
        "webkit_foreground",
    ):
        from macos_qa.background_only import run_background_only
        from macos_qa.packaging import record_archive

        record_archive()
        CONTROL.mkdir(mode=0o700)
        try:
            run_background_only(suite)
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite in (
        "packaging",
        "effects",
        "sequence",
        "launch",
        "browse",
        "exclusion",
        "gestures",
        "dialogs-installed",
        "appshot-fence",
    ) or suite.startswith(("cua", "upgrade")):
        from macos_qa.packaging import record_archive

        record_archive()
    if suite == "sequence":
        from macos_qa.sequence import run_sequence

        CONTROL.mkdir(mode=0o700)
        try:
            run_sequence(args.repetitions, stages=args.trace_stages)
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite == "effects":
        from macos_qa.effects import run_effects

        CONTROL.mkdir(mode=0o700)
        try:
            run_effects(
                args.repetitions, stages=args.trace_stages, paired=args.paired, block=args.block
            )
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite == "display-recovery":
        from macos_qa.display_recovery import guest

        CONTROL.mkdir(mode=0o700)
        try:
            guest(manual_lock=args.manual_lock)
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite == "signed-observation":
        from macos_qa.signed_observation import run_guest

        CONTROL.mkdir(mode=0o700)
        try:
            run_guest()
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite == "gestures":
        from macos_qa.installed_gestures import run_gestures

        CONTROL.mkdir(mode=0o700)
        try:
            run_gestures()
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite == "upgrade-continuity":
        from macos_qa.upgrade_continuity import run_upgrade_continuity

        assert args.continuity_phase is not None
        CONTROL.mkdir(mode=0o700)
        try:
            run_upgrade_continuity(args.continuity_phase)
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite.startswith("upgrade"):
        from macos_qa.upgrade import run_upgrade

        CONTROL.mkdir(mode=0o700)
        try:
            run_upgrade(suite == "upgrade-denied")
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite == "browse":
        from macos_qa.browse import verify_browse

        verify_browse()
        return
    if suite in ("cua", "cua-denied", "cua-screen-only", "cua-cancellation"):
        from macos_qa.cancellation import run_cancellation
        from macos_qa.cua import run_cua

        CONTROL.mkdir(mode=0o700)
        try:
            if suite == "cua-cancellation":
                run_cancellation()
            else:
                run_cua(suite, steal_focus=args.steal_focus)
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite == "exclusion":
        from macos_qa.exclusion import exclusion

        CONTROL.mkdir(mode=0o700)
        try:
            exclusion()
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite == "panel-recovery":
        from macos_qa.panel_guest import verify_guest

        verify_guest(args.phase)
        return
    if suite == "launch":
        from macos_qa.app_launch import run_app_launch

        launch_report = Results()
        CONTROL.mkdir(mode=0o700)
        try:
            run_app_launch(launch_report)
        finally:
            shutil.rmtree(CONTROL)
        if any(v.startswith(("FAIL", "BLOCKED")) for v in launch_report.results.values()):
            sys.exit(1)
        return
    if suite == "packaging":
        from macos_qa.packaging import verify_package

        verify_package()
        return
    if suite == "presence":
        from macos_qa.presence import verify_presence

        verify_presence()
        return
    report = Results()
    missing = set(missing_grants())
    report.record("status_reads_without_prompting", "PASS")
    if suite == "preflight":
        if missing:
            sys.exit(f"Missing guest grants: {', '.join(sorted(missing))}")
        return
    CONTROL.mkdir(mode=0o700)
    try:
        if suite == "takeover":
            from macos_qa.takeover import run_takeover

            run_takeover()
            return
        if suite == "operator":
            from macos_qa.operator_session import run_operator

            report.check("operator", run_operator, ", ".join(sorted(missing)))
        elif suite == "preview":
            from macos_qa.preview import preview

            report.check("preview", preview, ", ".join(sorted(missing - {"post_event"})))
        elif suite == "preview-regions":
            from macos_qa.preview_regions import preview_regions

            report.check("preview-regions", preview_regions, ", ".join(sorted(missing)))
        elif suite == "appshot-fence":
            from macos_qa.fence import run_fence

            blocked = ", ".join(sorted(missing))
            run_fence(lambda name, test: report.check(name, test, blocked), args.repetitions)
        elif suite == "dialogs-installed":
            from macos_qa.attachments import installed

            report.check("dialogs-installed", lambda: installed(report), ", ".join(sorted(missing)))
        elif suite == "appshot":
            from macos_qa.appshot import appshot

            report.check("appshot", appshot, ", ".join(sorted(missing)))
        elif suite == "shortcuts":
            from macos_qa.shortcuts import run_shortcuts

            report.check("shortcuts", run_shortcuts, ", ".join(sorted(missing)))
        elif suite == "sampler":
            report.check("sampler", sampler_tracks_changes, ", ".join(sorted(missing)))
        elif suite == "menu":
            report.check("menu", run_menu)
        elif suite == "cold":
            from macos_qa.cold import run_cold

            run_cold(report, missing)
        elif suite == "overlay":
            report.check("overlay_stacking", stacking)
        elif suite == "guidance":
            from macos_qa.guidance import run_guidance

            report.check("guidance", run_guidance, ", ".join(sorted(missing)))
        elif suite not in ("observation", "ax-revisions", "compact-context"):
            with fixture("Target") as target:
                bring_forward("Target", target)
                if suite in ("probes", "all"):
                    probes(report, target, missing)
                if suite in ("dialogs", "all"):
                    run_dialogs(report, missing)
                if suite == "scroll":
                    run_scroll(report, missing)
                elif suite not in ("probes", "dialogs"):
                    run_delivery(report, suite, target, missing)
        if suite in ("ax-revisions", "dialogs"):
            with fixture("Revisions", binary="Revisions") as pid:
                report.check("recycled-row", lambda: recycled_row(pid), ", ".join(sorted(missing)))
                env = {"REVISION_PID": str(pid), "REVISION_DIR": str(CONTROL)}
                for name in ("ax_revisions", "ax_surfaces"):
                    report.check(
                        name, lambda name=name: probe(name, **env), ", ".join(sorted(missing))
                    )
        if suite == "compact-context":
            with fixture("CompactContext", binary="CompactContext") as pid:
                env = {"COMPACT_PID": str(pid), "COMPACT_DIR": str(CONTROL)}
                report.check(
                    "compact_context_and_detail",
                    lambda: probe("compact_context_and_detail", **env),
                    ", ".join(sorted(missing)),
                )
                report.check(
                    "compact_context_open_menus",
                    lambda: probe("compact_context_open_menus", **env),
                    ", ".join(sorted(missing)),
                )
        if suite in ("observation", "all"):
            report.check("observation", observation, ", ".join(sorted(missing)))
    finally:
        shutil.rmtree(CONTROL)
    if any(v.startswith(("FAIL", "BLOCKED")) for v in report.results.values()):
        sys.exit(1)


if __name__ == "__main__":
    main()
