"""The guest approval against a fake Sky Box and Tart. No guest or lock is touched."""

import json
import os
import subprocess
from pathlib import Path
from typing import Any

import pytest

from macos_qa import approve_in_guest

BUSY = "sky-box: Another guest command is using this worktree\n"


class FakeHost:
    """A leased guest that another project may lock and park."""

    def __init__(self) -> None:
        self.phase = "completed"
        self.lease = "one"
        self.owner = os.getcwd()
        self.busy = 0  # Status calls that still find the worktree locked.
        self.park_under_approval = False
        self.broken = False
        self.replaced_on_wake = False
        self.calls: list[str] = []

    def run(
        self, command: list[Any], *, check: bool = False, **_: Any
    ) -> subprocess.CompletedProcess:
        code, out, error = 0, "", ""
        if command[0] == approve_in_guest.SKY_BOX:
            self.calls.append(command[-1])
            if command[-1] == "up":
                self.phase = "ready"
                self.lease = "two" if self.replaced_on_wake else self.lease
            elif self.busy:
                self.busy -= 1
                code, error = 1, BUSY
            else:
                out = json.dumps(
                    {
                        "backend": "tart",
                        "guest": f"sky-box-{self.lease}",
                        "lease_id": self.lease,
                        "owner_worktree": self.owner,
                        "phase": self.phase,
                    }
                )
        else:
            self.calls.append("exec")
            if self.park_under_approval:
                self.park_under_approval, self.phase = False, "parked"
            # A parked guest is suspended, so nothing can run in it.
            code, out = int(self.broken or self.phase == "parked"), b""
        if check and code:
            raise subprocess.CalledProcessError(code, command, out, error)
        return subprocess.CompletedProcess(command, code, out, error)


@pytest.fixture
def host(monkeypatch: pytest.MonkeyPatch) -> FakeHost:
    fake = FakeHost()
    monkeypatch.setattr(approve_in_guest.subprocess, "run", fake.run)
    monkeypatch.setattr("time.sleep", lambda _: None)
    return fake


def test_a_busy_lock_does_not_lose_the_approval(host: FakeHost) -> None:
    host.busy = 2
    approve_in_guest.main("accessibility")
    assert host.calls == ["status", "status", "status", "exec"]


def test_a_parked_guest_is_woken_before_the_approval(host: FakeHost) -> None:
    host.phase, host.busy = "parked", 1
    approve_in_guest.main("accessibility")
    assert host.calls == ["status", "status", "up", "status", "exec"]


def test_a_guest_parked_under_the_approval_gets_it_again(host: FakeHost) -> None:
    host.park_under_approval = True
    approve_in_guest.main("accessibility")
    assert host.calls == ["status", "exec", "status", "up", "status", "exec"]


def test_an_awake_guest_that_refuses_fails_at_once(host: FakeHost) -> None:
    host.broken = True
    with pytest.raises(subprocess.CalledProcessError):
        approve_in_guest.main("accessibility")
    assert host.calls == ["status", "exec", "status"]


def test_a_lock_that_never_clears_ends_the_wait(
    host: FakeHost, monkeypatch: pytest.MonkeyPatch
) -> None:
    host.busy = 1000
    monkeypatch.setattr(approve_in_guest, "WAIT_SECONDS", 0)
    with pytest.raises(SystemExit, match="Another guest command"):
        approve_in_guest.main("accessibility")
    assert host.calls == ["status"]


@pytest.mark.parametrize(("sent", "stored"), [(b"new file", b"new file"), (b"new", b"old")])
def test_a_cut_off_transfer_keeps_the_old_approvals(
    tmp_path: Path, sent: bytes, stored: bytes
) -> None:
    target = tmp_path / "approvals.plist"
    target.write_bytes(b"old")
    # The function keeps this test from killing a real replayd.
    script = "killall() { :; }" + approve_in_guest.REPLACE
    command = ["/bin/bash", "-c", script, "approve", str(target), "8"]
    subprocess.run(command, input=sent, check=False)
    assert target.read_bytes() == stored


@pytest.mark.parametrize("change", ["owner", "lease"])
def test_only_the_guest_first_leased_to_this_worktree_is_approved(
    host: FakeHost, change: str
) -> None:
    if change == "owner":
        host.owner = "/another/worktree"
    else:
        host.phase, host.replaced_on_wake = "parked", True
    with pytest.raises(SystemExit):
        approve_in_guest.main("accessibility")
    assert "exec" not in host.calls
