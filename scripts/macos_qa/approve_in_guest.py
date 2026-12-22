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
import shutil
import subprocess
import sys
from pathlib import Path

SKY_BOX = Path.home() / ".agents/skills/sky-box/scripts/sky-box"
SERVICES = {
    "screen-recording": "kTCCServiceScreenCapture",
    "accessibility": "kTCCServiceAccessibility",
}
APPROVE = r"""
set -euo pipefail
[[ $(sysctl -n kern.hv_vmm_present) == 1 ]] || { echo "This is not a virtual machine" >&2; exit 1; }

runtime=(/Users/admin/.local/share/sky-cua/bin/runtimes/darwin-arm64/*.app)
app=${runtime[0]}
client=$(/usr/libexec/PlistBuddy -c "Print :CFBundleIdentifier" "$app/Contents/Info.plist")
requirement=$(codesign -d -r- "$app" 2>/dev/null | sed -n "s/^designated => //p")
[[ -n $client && -n $requirement ]] || { echo "The installed app has no identity" >&2; exit 1; }
code=$(csreq -r="$requirement" -b /dev/stdout | xxd -p | tr -d "\n")

sudo -n sqlite3 "/Library/Application Support/com.apple.TCC/TCC.db" "
    INSERT OR REPLACE INTO access
        (service, client, client_type, auth_value, auth_reason, auth_version, csreq, flags)
    VALUES ('$1', '$client', 0, 2, 2, 1, X'$code', 0);"
sudo -n launchctl kickstart -k system/com.apple.tccd.system

if [[ $1 == kTCCServiceScreenCapture ]]; then
    program=$app/Contents/MacOS/$(/usr/libexec/PlistBuddy -c "Print :CFBundleExecutable" "$app/Contents/Info.plist")
    now=$(date -u "+%Y-%m-%d %H:%M:%S +0000")
    later=$(date -u -v+30d "+%Y-%m-%d %H:%M:%S +0000")
    defaults write "$HOME/Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals" \
        "$program" -dict \
        kScreenCaptureAlertableUsageCount -int 1 \
        kScreenCaptureApprovalLastAlerted -date "$now" \
        kScreenCaptureApprovalLastUsed -date "$now" \
        kScreenCapturePrivacyHintDate -date "$later" \
        kScreenCapturePrivacyHintPolicy -int 2592000
    killall replayd 2>/dev/null || true
fi
echo "Approved $1 for $client"
"""


def main(grant: str) -> None:
    service = SERVICES[grant]
    lease = json.loads(subprocess.check_output([SKY_BOX, "status"], timeout=60))
    if lease["backend"] != "tart" or Path(lease["owner_worktree"]) != Path.cwd():
        raise SystemExit("This worktree has no macOS guest")
    tart = shutil.which("tart") or "/opt/homebrew/bin/tart"
    command = [tart, "exec", lease["guest"], "/bin/bash", "-c", APPROVE, "approve", service]
    subprocess.run(command, check=True, timeout=60)


if __name__ == "__main__":
    main(sys.argv[1])
