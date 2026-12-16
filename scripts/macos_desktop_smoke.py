"""Run macOS desktop probes in the disposable Sky Box guest only."""

from __future__ import annotations

import argparse
import os
import platform
import re
import shutil
import sys
from pathlib import Path

from macos_qa.delivery import run_delivery
from macos_qa.dialogs import recycled_row, run_dialogs
from macos_qa.menu import run_menu
from macos_qa.observation import observation
from macos_qa.overlay import stacking
from macos_qa.probes import CONTROL, EVIDENCE, ROOT, Results, bring_forward, fixture, probe, probes
from macos_qa.scroll import run_scroll


def main() -> None:
    run_id = os.environ.get("SKY_BOX_RUN_ID")
    if not (
        __debug__
        and os.environ.get("SKY_BOX") == "1"
        and ROOT.parent == Path("/Users/admin/sky-box")
        and run_id == ROOT.name
    ):
        sys.exit("Run this check through sky-box test, never on a personal desktop")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "suite",
        nargs="?",
        choices=(
            "browse",
            "packaging",
            "upgrade",
            "upgrade-denied",
            "presence",
            "preflight",
            "dialogs",
            "dialogs-installed",
            "display-recovery",
            "probes",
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
            "chromium",
            "electron",
            "effects",
            "checked-effects",
            "sequence",
            "overlay",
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
            "cua-denied",
            "cua-screen-only",
            "exclusion",
            "panel-recovery",
            "all",
        ),
        default="all",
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
    args = parser.parse_args()
    if args.manual_lock and args.suite != "display-recovery":
        parser.error("--manual-lock requires display-recovery")
    suite = args.suite
    if args.steal_focus and suite != "cua-screen-only":
        parser.error("--steal-focus requires cua-screen-only")
    if args.phase:
        from macos_qa.panel_guest import select

        if suite != "panel-recovery":
            parser.error("--phase requires panel-recovery")
        try:
            select(args.phase)
        except ValueError as error:
            parser.error(str(error))
    EVIDENCE.mkdir(mode=0o700)
    print(platform.platform(), sys.version, flush=True)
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

        if args.repetitions < 1:
            parser.error("sequence needs at least one warm repetition")
        CONTROL.mkdir(mode=0o700)
        try:
            run_sequence(args.repetitions, stages=args.trace_stages)
        finally:
            shutil.rmtree(CONTROL)
        return
    if suite == "effects":
        from macos_qa.effects import run_effects

        if args.repetitions < 1 or args.block < 0:
            parser.error("effects needs a nonnegative block and at least one warm repetition")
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
    output = probe("status_reads_without_prompting")
    status = dict(re.findall(r"(accessibility|screen_capture|post_event): (true|false)", output))
    assert len(status) == 3, output
    report.record("status_reads_without_prompting", "PASS")
    print(status, flush=True)
    missing = {key for key, value in status.items() if value == "false"}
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
            run_fence(lambda name, test: report.check(name, test, blocked))
        elif suite == "dialogs-installed":
            from macos_qa.attachments import installed

            report.check("dialogs-installed", lambda: installed(report), ", ".join(sorted(missing)))
        elif suite == "appshot":
            from macos_qa.appshot import appshot

            report.check("appshot", appshot, ", ".join(sorted(missing)))
        elif suite == "shortcuts":
            from macos_qa.shortcuts import run_shortcuts

            report.check("shortcuts", run_shortcuts, ", ".join(sorted(missing)))
        elif suite == "menu":
            report.check("menu", run_menu)
        elif suite == "cold":
            from macos_qa.cold import run_cold

            run_cold(report, missing)
        elif suite == "overlay":
            report.check("overlay_stacking", stacking)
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
        if suite in ("observation", "all"):
            report.check("observation", observation, ", ".join(sorted(missing)))
    finally:
        shutil.rmtree(CONTROL)
    if any(v.startswith(("FAIL", "BLOCKED")) for v in report.results.values()):
        sys.exit(1)


if __name__ == "__main__":
    main()
