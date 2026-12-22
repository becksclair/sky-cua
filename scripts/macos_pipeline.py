#!/usr/bin/env python3
"""Test each new commit on `main` in the background, and release a tested one on request.

A LaunchAgent does all the work, one job at a time. A shell from SSH cannot sign the app, and
one fixed checkout gives a candidate and its release the same bytes. `retry` and `release`
only leave a request for the agent.
"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import json
import os
import plistlib
import shutil
import signal
import subprocess
import sys
import tarfile
import time
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
STATE = Path.home() / ".local/state/sky-cua/pipeline"
CHECKOUT = STATE / "checkout"
CANDIDATES = STATE / "candidates"
RELEASES = STATE / "releases"
CONFIG = STATE / "config.json"
REQUEST = STATE / "request.json"
CLAIMED = STATE / "claimed-request.json"
PUBLISHING = STATE / "publishing.json"
LAST_WAVE = STATE / "last-wave.json"
LOG = STATE / "pipeline.log"

LABEL = "dev.bex.sky-cua.pipeline"
AGENT = Path.home() / f"Library/LaunchAgents/{LABEL}.plist"
PYTHON = (sys.executable, "-B")
PACKAGE = "sky-cua-darwin-arm64"
ARCHIVE = f"{PACKAGE}.tar.gz"
KEPT = 5
# The release command requires these too. Here they fail before the long wave.
CHECKS = ("verify-rust", "verify-python")
# The service answers within 30 s, so a longer silence means that no request is running.
QUIET = 35
IDLE_WAIT = 900
QUIT = 12


class StepFailed(RuntimeError):
    pass


FAILURES = (StepFailed, AssertionError, OSError, subprocess.CalledProcessError)


def read(path: Path) -> dict[str, Any]:
    return json.loads(path.read_bytes()) if path.is_file() else {}


def write(path: Path, value: Mapping[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    pending = path.with_suffix(".pending")
    pending.write_text(json.dumps(value, indent=2) + "\n")
    pending.replace(path)


def git(*args: str) -> str:
    return subprocess.check_output(["git", "-C", str(CHECKOUT), *args], text=True).strip()


def log(message: str) -> None:
    print(time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), message, flush=True)


def release_tag(commit: str) -> str | None:
    return next(iter(git("tag", "--points-at", commit, "standalone-v*").splitlines()), None)


def previous_release(commit: str) -> str:
    """The newest release before this commit, whose verified archive has to be here."""
    tags = git("tag", "--merged", commit, "--sort=-v:refname", "standalone-v*").splitlines()
    if not tags:
        raise StepFailed("there is no earlier release")
    folder = RELEASES / tags[0]
    try:
        report = read(folder / "archive.json")
    except ValueError:  # The verifier stopped early.
        report = {}
    if report.get("release_eligible") is not True or "first_mismatch" in report:
        raise StepFailed(f"no verified archive of {tags[0]}. Add it with `setup --previous`")
    with (folder / ARCHIVE).open("rb") as archive:
        if hashlib.file_digest(archive, "sha256").hexdigest() != report["sha256"]:
            raise StepFailed(f"the archive of {tags[0]} changed after its verification")
    return tags[0]


class Job:
    """One candidate or release: a folder with the output of each step and the result."""

    def __init__(self, folder: Path, commit: str):
        self.folder = folder
        self.commit = commit
        self.result: dict[str, Any] = {"commit": commit, "state": "running", "seconds": {}}
        folder.mkdir(parents=True, exist_ok=True)

    def step(
        self,
        name: str,
        command: Sequence[str | Path],
        *,
        cwd: Path = CHECKOUT,
        env: Mapping[str, str] | None = None,
    ) -> Path:
        """Run one command. When the agent has to stop, the command gets time to clean up."""
        log(f"{self.folder.name}: {name}")
        self.result["step"] = name
        write(self.folder / "result.json", self.result)
        output, errors = self.folder / f"{name}.json", self.folder / f"{name}.log"
        started = time.monotonic()
        with output.open("wb") as out, errors.open("wb") as err:
            child = subprocess.Popen(command, cwd=cwd, env=env, stdout=out, stderr=err)
            try:
                code = child.wait()
            except BaseException:
                child.terminate()
                child.wait()
                raise
        self.result["seconds"][name] = round(time.monotonic() - started, 1)
        if code:
            raise StepFailed(f"{name} exited {code}. See {output} and {errors}")
        return output

    def verify(self, name: str, archive: Path, expected: str, *args: str | Path) -> Path:
        script = "scripts/verify_darwin_release.py"
        command = (*PYTHON, script, "--archive", archive, "--expected", expected, *args)
        return self.step(name, command)

    def build(self) -> Path:
        self.step("build", (*PYTHON, "install.py", "build"))
        return Path(shutil.copy2(CHECKOUT / "dist" / ARCHIVE, self.folder / ARCHIVE))

    def wave(self, archive: Path, expected: str, previous: str, baseline: str | None) -> None:
        """Run the QA wave. A repeated job continues from its own last wave."""
        folders = sorted(self.folder.glob("wave-*"))
        output = self.folder / f"wave-{len(folders) + 1:02}"
        own = [folder / "wave.json" for folder in folders if (folder / "wave.json").is_file()]
        baseline = str(own[-1]) if own else baseline
        before = str(RELEASES / previous / ARCHIVE)
        env = {
            **os.environ,
            **read(CONFIG)["inputs"],
            "MACOS_QA_PREVIOUS_ARCHIVE": before,
            "MACOS_QA_FENCE_BASE": before,
        }
        command = [*PYTHON, "scripts/macos_qa/run_wave.py", "--archive", archive]
        command += ["--expected", expected, "--output", output]
        if baseline:
            command += ["--reuse-from", baseline]
        self.result["wave"] = str(output / "wave.json")
        try:
            self.step("wave", command, env=env)
        finally:
            # Each suite has its own result, so the next commit reuses what a failed wave passed.
            if Path(self.result["wave"]).is_file():
                write(LAST_WAVE, {"path": self.result["wave"]})

    def finish(self, error: BaseException | None) -> None:
        minutes = sum(self.result["seconds"].values()) / 60
        self.result["state"] = "failed" if error else "passed"
        self.result["finished_at"] = time.time()
        if error:
            self.result["error"] = str(error) or repr(error)
        write(self.folder / "result.json", self.result)
        log(f"{self.folder.name}: {self.result['state']} after {minutes:.1f} min. {error or ''}")
        report(self.commit, "failure" if error else "success", f"{minutes:.0f} min")


def report(commit: str, state: str, description: str) -> None:
    """Show the result beside the commit on GitHub. Nothing depends on it."""
    command = ["gh", "api", "--silent", f"repos/{{owner}}/{{repo}}/statuses/{commit}"]
    command += ["-f", f"state={state}", "-f", "context=macos-qa"]
    command += ["-f", f"description={description}"]
    if subprocess.run(command, cwd=CHECKOUT, check=False).returncode:
        log("could not post the commit status")


def test_candidate(commit: str) -> None:
    job = Job(CANDIDATES / commit, commit)
    report(commit, "pending", "running")
    error = None
    try:
        previous = previous_release(commit)
        for check in CHECKS:
            job.step(check, ("just", check))
        archive = job.build()
        compare = ("--compare-components", RELEASES / previous / "archive.json")
        verified = read(job.verify("archive", archive, commit, *compare))
        job.wave(archive, commit, previous, read(LAST_WAVE).get("path"))
        if "exclusion" in verified["component_comparison"]["required_suites"]:
            # The one release check outside the wave.
            output = job.folder / f"exclusion-{time.time_ns()}"
            script = "scripts/macos_qa/record_exclusion.py"
            job.step("exclusion", (*PYTHON, script, archive, output))
    except FAILURES as failure:
        error = failure
    job.finish(error)
    prune()


def prune() -> None:
    """Keep every result, but only the newest archives and signed apps."""
    signed = CHECKOUT / "target/signed"
    for parent in (CANDIDATES, signed):
        folders = sorted(parent.glob("*"), key=lambda folder: folder.stat().st_mtime)
        for folder in folders[:-KEPT]:
            if parent == signed:
                shutil.rmtree(folder)
                continue
            for archive in folder.rglob(ARCHIVE):
                archive.unlink()


def publish(commit: str, request: Mapping[str, Any]) -> None:
    """Commit the version and push it with its tag. A failed check publishes nothing."""
    write(PUBLISHING, {"commit": commit, "requested_at": request["at"]})
    error = None
    try:
        command = (*PYTHON, "install.py", "release", *request["version"])
        Job(CANDIDATES / commit / "publish", commit).step("release", command)
    except StepFailed as failure:
        error = failure
    if not settle_publication():
        raise error or StepFailed("the release command published nothing")


def settle_publication() -> bool:
    """Find out whether our tag reached the remote, also after a crash. If not, undo it."""
    started = read(PUBLISHING)
    if tag := release_tag("HEAD"):
        # A tag object holds its author and time, so another producer's is never equal.
        ours = git("rev-parse", f"refs/tags/{tag}")
        theirs = git("ls-remote", "origin", f"refs/tags/{tag}").split()[:1]
        if theirs == [ours] and git("rev-parse", "HEAD^") == started["commit"]:
            result = {"state": "tagged", "requested_at": started["requested_at"]}
            write(RELEASES / tag / "result.json", result)
            CLAIMED.unlink(missing_ok=True)  # One request publishes once.
            PUBLISHING.unlink()
            return True
        if git("rev-parse", "HEAD") != started["commit"]:
            git("tag", "--delete", tag)
    git("reset", "--quiet", "--hard", started["commit"])
    PUBLISHING.unlink()
    return False


def finish_release(tag: str) -> None:
    """Build the tag, compare it with its candidate, and prove and install the package."""
    folder = RELEASES / tag
    requested = read(folder / "result.json").get("requested_at")
    git("reset", "--quiet", "--hard", tag)
    commit, parent = git("rev-parse", "HEAD"), git("rev-parse", "HEAD^")
    tested = CANDIDATES / parent
    job = Job(folder, commit)
    job.result["requested_at"] = requested
    error = None
    try:
        previous = previous_release(parent)
        archive = job.build()
        compare = ("--candidate-archive", tested / ARCHIVE)
        receipt = ("--candidate-receipt", tested / "archive.json")
        job.verify("archive", archive, tag, *compare, *receipt)
        check_lifecycle(job, archive, tag, previous)
        job.wave(archive, tag, previous, read(tested / "result.json")["wave"])
        install_here(job, archive, tag)
        shutil.rmtree(folder / "lifecycle")
    except FAILURES as failure:
        error = failure
    job.finish(error)


def check_lifecycle(job: Job, archive: Path, tag: str, previous: str) -> None:
    """Install, roll back, restore and reinstall in a throwaway home."""
    folder = job.folder / "lifecycle"
    shutil.rmtree(folder, ignore_errors=True)
    home, data = folder / "home", folder / "home/data"
    data.mkdir(parents=True)
    env = {"HOME": str(home), "XDG_DATA_HOME": str(data), "PATH": "/usr/bin:/bin"}
    old = RELEASES / previous / ARCHIVE
    for name, source in (("new", archive), ("old", old)):
        with tarfile.open(source) as package:
            package.extractall(folder / name, filter="tar")
    for name, version in (
        ("clean-install", "new"),
        ("rollback", "old"),
        ("restore", "new"),
        ("reinstall", "new"),
    ):
        command = (*PYTHON, "install.py", "install")
        job.step(name, command, cwd=folder / version / PACKAGE, env=env)
        source, expected = (archive, tag) if version == "new" else (old, previous)
        installed = ("--installed-root", home / ".local/share/sky-cua")
        job.verify(f"{name}-verified", source, expected, *installed)
    command = ("bun", "run", "acceptance:installed-transcript", "--")
    root = f"--runtime-root={data / 'sky-cua'}"
    job.step("transcript", (*command, root, "--json"), cwd=CHECKOUT / "runtime/cua-node")


def traffic(pid: int) -> list[list[str]]:
    """Queued bytes and byte counters of every socket that the service has open."""
    command = ["/usr/sbin/netstat", "-anv", "-f", "unix"]
    rows = [line.split() for line in subprocess.check_output(command, text=True).splitlines()]
    return sorted(row for row in rows if f"sky-cua-service:{pid}" in row)


def wait_until_idle(pid: int) -> None:
    """Do not stop the service while it works for an agent."""
    started = since = time.monotonic()
    last = traffic(pid)
    while time.monotonic() - since < QUIET:
        if time.monotonic() - started > IDLE_WAIT:
            raise StepFailed("an agent kept using the installed service")
        time.sleep(1)
        if (now := traffic(pid)) != last:
            since, last = time.monotonic(), now


def install_here(job: Job, archive: Path, tag: str) -> None:
    """Install on this Mac, and replace a service that still runs the old build."""
    from macos_qa import packaging

    root = Path.home() / ".local/share/sky-cua"
    endpoint = Path.home() / ".cache/sky-cua/service.sock"

    def service() -> int | None:
        with contextlib.suppress(OSError):  # It does not run, or it is quitting.
            return packaging.service_pid(endpoint)
        return None

    before = service()
    command = (*PYTHON, "install.py", "install")
    job.step("install", command, cwd=job.folder / "lifecycle/new" / PACKAGE)
    job.verify("installed", archive, tag, "--installed-root", root)
    if before and service() == before:
        wait_until_idle(before)
        # The installation deleted its files, so only the socket can still identify it.
        if service() == before:
            os.kill(before, signal.SIGTERM)
        deadline = time.monotonic() + QUIT
        while service() == before:
            if time.monotonic() > deadline:
                raise StepFailed("the old service did not quit")
            time.sleep(0.1)
    job.step("doctor", (root / "bin/sky-cua-client", "doctor"))
    after = service()
    if not after or after == before:
        raise StepFailed("the new service did not start")
    if not packaging.executable(after).resolve().is_relative_to(root.resolve()):
        raise StepFailed(f"the service runs from {packaging.executable(after)}")


def failed_release() -> str | None:
    """The newest release, if it is published but its checks or its installation failed."""
    tag = next(iter(git("tag", "--list", "--sort=-v:refname", "standalone-v*").splitlines()), "")
    return tag if read(RELEASES / tag / "result.json").get("state") == "failed" else None


def newest() -> str:
    """Move the checkout to `origin/main`, and continue with the code of that commit."""
    git("fetch", "--quiet", "--tags", "origin", "main")
    commit = git("rev-parse", "origin/main")
    if git("rev-parse", "HEAD") != commit:
        git("checkout", "--quiet", "main")
        git("reset", "--quiet", "--hard", commit)
        os.execv(sys.executable, [*PYTHON, str(CHECKOUT / "scripts/macos_pipeline.py"), "work"])
    return commit


def claim() -> dict[str, Any]:
    """The newest request. It stays claimed until it is done, also after a restart."""
    if REQUEST.exists():
        REQUEST.replace(CLAIMED)
    return read(CLAIMED)


def work_once() -> bool:
    """Do the next job. False means that there is nothing to do."""
    if PUBLISHING.exists():
        settle_publication()
    for path in RELEASES.glob("*/result.json"):
        if read(path)["state"] in {"tagged", "running"}:
            finish_release(path.parent.name)
            return True

    commit = newest()
    request = claim()
    released, failed = release_tag(commit), failed_release()
    if request and failed and (request["action"] == "retry" or released == failed):
        CLAIMED.unlink()
        finish_release(failed)
        return True
    if released:
        CLAIMED.unlink(missing_ok=True)
        if request:
            log(f"nothing to do: {commit} is {released}")
        return False

    def state() -> str | None:
        return read(CANDIDATES / commit / "result.json").get("state")

    ran = state() not in {"passed", "failed"} or bool(request and state() == "failed")
    if ran:
        test_candidate(commit)
        request = claim()
    if request.get("action") == "release":
        try:
            if state() != "passed":
                raise StepFailed("the candidate failed")
            publish(commit, request)
            return True
        except FAILURES as error:
            if PUBLISHING.exists():
                raise  # The remote did not answer. The next start has to ask it again.
            if newest() != commit:
                log("main moved. The release waits for the newest commit")
                return True
            log(f"release refused: {error}")
    CLAIMED.unlink(missing_ok=True)
    return ran or bool(request)


def ask(action: str, **details: Any) -> None:
    write(REQUEST, {"action": action, "at": time.time(), **details})
    subprocess.run(["launchctl", "kickstart", f"gui/{os.getuid()}/{LABEL}"], check=True)
    print(f"Requested. Follow {LOG}")


def setup(inputs: list[str], previous: tuple[str, Path] | None) -> None:
    config = read(CONFIG).get("inputs", {})
    config.update(item.split("=", 1) for item in inputs)
    for name, path in config.items():
        if not Path(path).exists():
            raise SystemExit(f"{name}: no such file: {path}")
    write(CONFIG, {"inputs": config})
    if not CHECKOUT.exists():
        command = ["git", "-C", str(ROOT), "remote", "get-url", "origin"]
        origin = subprocess.check_output(command, text=True).strip()
        subprocess.run(["git", "clone", "--branch", "main", origin, str(CHECKOUT)], check=True)
    if previous:
        tag, archive = previous
        job = Job(RELEASES / tag, git("rev-parse", f"{tag}^{{commit}}"))
        copy = Path(shutil.copy2(archive, job.folder / ARCHIVE))
        job.verify("archive", copy, tag)
        write(job.folder / "result.json", {**job.result, "state": "passed"})

    script = f'exec python3.14 -B "{CHECKOUT}/scripts/macos_pipeline.py" work'
    AGENT.write_bytes(
        plistlib.dumps(
            {
                "Label": LABEL,
                "ProgramArguments": ["/bin/zsh", "-l", "-c", script],
                "RunAtLoad": True,
                "StartInterval": 120,
                # The default type slows the processor and disk down.
                "ProcessType": "Interactive",
                # A stopped wave first releases its guests.
                "ExitTimeOut": 180,
                "StandardOutPath": str(LOG),
                "StandardErrorPath": str(LOG),
            }
        )
    )
    domain = f"gui/{os.getuid()}"
    subprocess.run(["launchctl", "bootout", f"{domain}/{LABEL}"], check=False)
    subprocess.run(["launchctl", "bootstrap", domain, str(AGENT)], check=True)


def status() -> None:
    results = [*CANDIDATES.glob("*/result.json"), *RELEASES.glob("*/result.json")]
    for path in sorted(results, key=lambda path: path.stat().st_mtime)[-10:]:
        result = read(path)
        minutes = sum(result.get("seconds", {}).values()) / 60
        detail = result.get("error") or (result["state"] == "running" and result["step"]) or ""
        print(f"{path.parent.name[:24]:24} {result['state']:8} {minutes:5.1f} min  {detail}")
    # A refused release publishes nothing, so only the log knows about it.
    if LOG.exists() and (lines := LOG.read_text().splitlines()):
        print(f"\nLast event: {lines[-1]}")


def main(argv: Sequence[str] | None = None) -> None:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("status", help="show the newest candidates and releases")
    commands.add_parser("retry", help="try a failed candidate or release again")
    commands.add_parser("work", help="do everything that is due (the LaunchAgent runs this)")
    install = commands.add_parser("setup", help="clone the checkout and start the LaunchAgent")
    install.add_argument("--input", action="append", default=[], metavar="MACOS_QA_NAME=PATH")
    install.add_argument("--previous", nargs=2, metavar=("TAG", "ARCHIVE"))
    release = commands.add_parser("release", help="release the newest commit once it has passed")
    bump = release.add_mutually_exclusive_group()
    bump.add_argument("--version", metavar="X.Y.Z")
    for part in ("patch", "minor", "major"):
        bump.add_argument(f"--{part}", dest="bump", action="store_const", const=f"--{part}")
    args = parser.parse_args(argv)

    if args.command == "setup":
        setup(args.input, (args.previous[0], Path(args.previous[1])) if args.previous else None)
    elif args.command == "status":
        status()
    elif args.command == "retry":
        ask("retry")
    elif args.command == "release":
        version = ["--version", args.version] if args.version else [args.bump or "--patch"]
        ask("release", version=version)
    else:
        if CHECKOUT.resolve() != ROOT:
            raise SystemExit(f"`work` resets its checkout, so it runs only in {CHECKOUT}")
        signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
        while work_once():
            pass


if __name__ == "__main__":
    main()
