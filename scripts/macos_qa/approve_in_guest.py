"""Approve the installed service in this worktree's disposable guest.

Usage: approve_in_guest.py screen-recording|accessibility

This writes what the switch in System Settings writes, bound to the same code signature.
For screen recording it also records the answer to the dialog that macOS shows at the
first capture. It works only inside a virtual machine that Sky Box leased to this worktree,
whose image has System Integrity Protection off. The suites then check with the service
itself which permissions it has.
"""

from __future__ import annotations

import json
import plistlib
import shutil
import subprocess
import sys
from datetime import UTC, datetime, timedelta
from pathlib import Path
from urllib.parse import quote

SKY_BOX = Path.home() / ".agents/skills/sky-box/scripts/sky-box"
TART = shutil.which("tart") or "/opt/homebrew/bin/tart"
SERVICES = {
    "screen-recording": "kTCCServiceScreenCapture",
    "accessibility": "kTCCServiceAccessibility",
}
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
    replace = 'killall -9 replayd; mkdir -p "$(dirname "$1")" && cat > "$1.new" && mv "$1.new" "$1"'
    in_guest(guest, replace, APPROVALS, data=plistlib.dumps(approvals))


def main(grant: str) -> None:
    lease = json.loads(subprocess.check_output([SKY_BOX, "status"], timeout=60))
    if lease["backend"] != "tart" or Path(lease["owner_worktree"]) != Path.cwd():
        raise SystemExit("This worktree has no macOS guest")
    approve(lease["guest"], grant)


if __name__ == "__main__":
    main(sys.argv[1])
