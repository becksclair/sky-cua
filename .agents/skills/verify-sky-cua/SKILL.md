---
name: verify-sky-cua
description: Verify changes to Sky CUA’s real Linux desktop behavior on isolated X11. Use for launch, discovery, semantic actions, keyboard, pointer or capture changes. Skip for headless tests, docs, browser and phone work.
---

# Verify Sky CUA on a private desktop

From the checkout under test, pick the affected journeys from the [feature map](features/README.md).
Use a free display on a Linux session with the repo toolchain, Python 3, rsync, setsid,
xpra, Openbox, xdotool, AT-SPI, GStreamer and Zenity.

```bash
v=.agents/skills/verify-sky-cua/scripts/verify.sh
export VERIFY_HOST=local VERIFY_DISPLAY=:147
"$v" all --journey keyboard
```

Repeat `--journey` to share one launch. Omit it for all four journeys when
shared paths change. From another machine, set `VERIFY_HOST=asgard` for SSH.
Use one run per checkout and host at a time. Leave the session’s
`XDG_RUNTIME_DIR` intact. The harness selects a display-specific socket,
private config and state. Never install, use the regular service or stop by name.

`all` syncs, checks the release build with Cargo, launches, runs doctor and
drives through [MCP](scripts/drive_isolated.py). It attempts teardown and
pull even on a failed launch or drive. The scratch build reuses unchanged
artifacts. Tear down any active run before rebuilding after edits.
For `VERIFY_HOST=local` only, `VERIFY_PROFILE=dev` speeds up relinks.
A dev daemon can overflow its worker stack during `observe`. Report that
failure separately. If using `RUST_MIN_STACK=16777216` for diagnosis,
disclose the workaround and confirm the result on stock release.

For repeated probes of **unchanged** code, run `"$v" sync`, `build`, `launch`
and `doctor` in order with the same exports and a unique `VERIFY_RUN_ID`.
Require `verdict=drivable` before `"$v" drive --journey semantic` or
`"$v" cli list-windows`. Always run `"$v" teardown` then `"$v" pull` for
that run, including after interruption. If ensure is still recording X, retry
teardown after it finishes. Stop on an ownership mismatch.

Check the exit status, `doctor.txt`, selected results in `summary.json` and
`teardown.txt` for no residue and unchanged foreign daemons. Inspect
`steps.jsonl`, images and app output for the actual effect. Keep evidence
private in the printed `artifacts/verify-sky-cua/<run-id>/` directory.
Report the build, journeys, observed effects and any unverified paths.
