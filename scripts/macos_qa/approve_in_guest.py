"""Approve the installed service in this worktree's disposable guest.

Usage: approve_in_guest.py screen-recording|accessibility

This writes what the switch in System Settings writes, bound to the same code signature.
For screen recording it also records the answer to the dialog that macOS shows at the
first capture. It works only inside a virtual machine that Sky Box leased to this worktree,
whose image has System Integrity Protection off. The suites then check with the service
itself which permissions it has.

Another project that needs a guest place may park this one between two suites. Sky Box then
holds the worktree's lock, and afterwards the guest is suspended. This program waits for the
lock and wakes the guest with `sky-box up`, which stages what MACOS_QA_SUITE names.
"""

from __future__ import annotations

import json
import plistlib
import shutil
import subprocess
import sys
import time
from datetime import UTC, datetime, timedelta
from pathlib import Path
from urllib.parse import quote

SKY_BOX = Path.home() / ".agents/skills/sky-box/scripts/sky-box"
TART = shutil.which("tart") or "/opt/homebrew/bin/tart"
SERVICES = {
    "screen-recording": "kTCCServiceScreenCapture",
    "accessibility": "kTCCServiceAccessibility",
}
BUSY = ("Another guest command is using", "Finish the active guest operation first")
WAIT_SECONDS = 1800  # As long as a wave waits for a guest by default.
APP = "/Users/admin/.local/share/sky-cua/bin/runtimes/darwin-arm64/Sky CUA Service.app"
APPROVALS = (
    "/Users/admin/Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist"
)
APPROVE = r"""
set -euo pipefail
[[ $(sysctl -n kern.hv_vmm_present) == 1 ]] || { echo "This is not a virtual machine" >&2; exit 1; }

app=$2
client=$(/usr/libexec/PlistBuddy -c "Print :CFBundleIdentifier" "$app/Contents/Info.plist")
requirement=$(codesign -d -r- "$app" 2>/dev/null | sed -n "s/^designated => //p")
[[ -n $client && -n $requirement ]] || { echo "The installed app has no identity" >&2; exit 1; }
code=$(csreq -r="$requirement" -b /dev/stdout | xxd -p | tr -d "\n")

sudo -n sqlite3 "/Library/Application Support/com.apple.TCC/TCC.db" "
    INSERT OR REPLACE INTO access
        (service, client, client_type, auth_value, auth_reason, auth_version, csreq, flags)
    VALUES ('$1', '$client', 0, 2, 2, 1, X'$code', 0);"
sudo -n launchctl kickstart -k system/com.apple.tccd.system
echo "Approved $1 for $client"
"""
# A guest that is suspended during the transfer must not leave half a file behind.
REPLACE = r"""
killall -9 replayd
mkdir -p "$(dirname "$1")" && cat > "$1.new" && [[ $(wc -c < "$1.new") -eq $2 ]] && mv "$1.new" "$1"
"""


def in_guest(guest: str, script: str, *args: str, data: bytes = b"") -> bytes:
    command = [TART, "exec", "-i", guest, "/bin/bash", "-c", script, "approve", *args]
    done = subprocess.run(command, check=True, input=data, stdout=subprocess.PIPE, timeout=60)
    return done.stdout


def approve(guest: str, grant: str) -> None:
    print(in_guest(guest, APPROVE, SERVICES[grant], APP).decode().strip())
    if grant != "screen-recording":
        return
    # replayd reads this file only when it starts, and writes it back when it quits.
    stored = in_guest(guest, 'cat "$1" 2>/dev/null || true', APPROVALS)
    approvals = plistlib.loads(stored) if stored else {}
    now = datetime.now(UTC).replace(tzinfo=None, microsecond=0)
    approvals[f"file://{quote(APP)}/"] = {
        "kScreenCaptureAlertableUsageCount": 1,
        "kScreenCaptureApprovalLastAlerted": now,
        "kScreenCaptureApprovalLastUsed": now,
        "kScreenCapturePrivacyHintDate": now + timedelta(days=30),
        "kScreenCapturePrivacyHintPolicy": 30 * 24 * 3600,
    }
    data = plistlib.dumps(approvals)
    in_guest(guest, REPLACE, APPROVALS, str(len(data)), data=data)


def sky_box(*args: str, deadline: float, timeout: float | None = None) -> str:
    """Run Sky Box, after any operation on this worktree that is still ending."""
    while True:
        done = subprocess.run([SKY_BOX, *args], capture_output=True, text=True, timeout=timeout)
        if done.returncode == 0:
            return done.stdout
        busy = any(reason in done.stderr for reason in BUSY)
        if not busy or time.monotonic() >= deadline:
            raise SystemExit(done.stderr.strip() or f"sky-box {args[-1]} failed")
        time.sleep(2)


def leased_guest(deadline: float, lease_id: str | None = None) -> dict:
    """This worktree's macOS guest. `lease_id` refuses any lease but that one."""
    lease = json.loads(sky_box("status", deadline=deadline, timeout=60))
    if lease["backend"] != "tart" or Path(lease["owner_worktree"]) != Path.cwd():
        raise SystemExit("This worktree has no macOS guest")
    if lease_id not in (None, lease["lease_id"]):
        raise SystemExit("This worktree's guest was replaced")
    return lease


def main(grant: str) -> None:
    deadline = time.monotonic() + WAIT_SECONDS
    lease = leased_guest(deadline)
    first = lease["lease_id"]
    while True:
        if lease["phase"] != "parked":
            try:
                approve(lease["guest"], grant)
                return
            except subprocess.SubprocessError:
                # Only a guest that was parked under the approval gets another try.
                lease = leased_guest(deadline, first)
                if lease["phase"] != "parked":
                    raise
        if time.monotonic() >= deadline:
            raise SystemExit("The guest did not stay awake long enough to approve it")
        print("Another project parked the guest. Waking it.", file=sys.stderr, flush=True)
        # `up` may build first, so only the wave can bound it. It stops this whole session.
        sky_box("--wait", str(int(deadline - time.monotonic())), "up", deadline=deadline)
        lease = leased_guest(deadline, first)


if __name__ == "__main__":
    main(sys.argv[1])
