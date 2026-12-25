"""Headless checks for how the macOS QA harness builds, samples, probes and batches."""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from collections.abc import Callable, Iterator
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from types import SimpleNamespace

import pytest

import macos_desktop_smoke as smoke
from macos_qa import background_only, cua, presence, probes

SOURCES = Path(__file__).parent / "macos_qa"
DAEMON = {"sky-cua-client", "sky-cua-service", "sky-cua-overlay-host"}
TESTS = {"tests/sky-cua-macos-core", "tests/sky-cua-ax", "tests/sky-cua-macos"}
BOTH = TESTS | DAEMON | {"Fixture", "CompactContext", "Revisions"}

# Stand-ins for the Apple and Rust toolchains. Every call is logged.
TOOLS = {
    "xcrun": """
[[ "$*" != *--version* ]] || { echo "${FAKE_TOOLCHAIN:-one}"; exit; }
[[ "$*" != *--show-sdk* ]] || { echo sdk; exit; }
[[ ${SDKROOT:-} == sdk ]] || { echo "compiled against another SDK" >&2; exit 1; }
out=${*: -1}
echo "compile $(basename "$out")" >>calls.log
if [[ -n ${FAKE_PARALLEL:-} ]]; then
    touch "started.$(basename "$out")"
    for _ in {1..100}; do
        started=(started.*)
        ((${#started[@]} < FAKE_PARALLEL)) || break
        sleep 0.05
    done
    ((${#started[@]} >= FAKE_PARALLEL)) || { echo "compiled alone" >&2; exit 1; }
fi
echo partial >"$out"
chmod +x "$out"
[[ ${FAKE_FAIL:-} != "$(basename "$out")" ]] || { echo "broken source" >&2; exit 1; }
echo "$*" >"$out"
""",
    "cargo": """
echo "cargo $*" >>calls.log
mkdir -p target/debug
if [[ $1 == nextest ]]; then
    rows=
    for name in sky_cua_macos_core sky_cua_ax sky_cua_macos sky-cua-service; do
        [[ " $* " == *" ${name//_/-} "* ]] || continue
        install -m 755 /dev/null "target/debug/$name-1234"
        rows+=',"'$name'":{"binary-name":"'$name'","binary-path":"target/debug/'$name'-1234"}'
    done
    echo '{"rust-binaries":{'"${rows#,}"'}}'
else
    # Cargo leaves a binary that is already current at its old modification time.
    touch -t 200001010000 target/debug/sky-cua-{client,service,overlay-host}
fi
""",
    "uv": 'echo "$PWD/python/bin/python3.12"',
    "rsync": 'echo rsync >>calls.log; mkdir -p "${*: -1}/python3.12"; touch "${*: -1}/python3.12/os.py"',
    # The BSD forms of these are what the script uses on a Mac.
    # A clone keeps the modification time of its source.
    "cp": '[[ $1 != -c ]] || { shift; set -- -p "$@"; }; exec /bin/cp "$@"',
    "stat": "echo 1 1",
}


@pytest.fixture
def stage(tmp_path: Path) -> Callable[..., tuple[set[str], list[str]]]:
    """Run build.sh in a synthetic checkout. Returns the staged files and tool calls."""
    (tmp_path / "scripts").mkdir()
    shutil.copytree(SOURCES, tmp_path / "scripts/macos_qa")
    tools = tmp_path / "tools"
    tools.mkdir()
    for name, body in TOOLS.items():
        (tools / name).write_text(f"#!/bin/bash\nset -e\n{body}\n")
        (tools / name).chmod(0o755)
    python = tmp_path / "python/bin/python3.12"
    python.parent.mkdir(parents=True)
    python.write_text(f'#!/bin/sh\nexec "{sys.executable}" "$@"\n')
    python.chmod(0o755)
    (tmp_path / "python/lib/python3.12").mkdir(parents=True)

    def run(suite: str, *, code: int = 0, **env: str) -> tuple[set[str], list[str]]:
        calls = tmp_path / "calls.log"
        calls.write_text("")
        result = subprocess.run(
            ["bash", "scripts/macos_qa/build.sh"],
            cwd=tmp_path,
            env={
                "HOME": str(tmp_path),
                "PATH": f"{tools}:/usr/bin:/bin:/usr/sbin:/sbin:/usr/bin/core_perl",
                "MACOS_QA_SUITE": suite,
                **env,
            },
            capture_output=True,
            text=True,
        )
        assert result.returncode == code, result.stderr
        root = tmp_path / "target/macos-qa"
        staged = {str(p.relative_to(root)) for p in root.rglob("*") if p.is_file()}
        # The Python runtime always travels.
        runtime = {"bin/python3.12", "lib/python3.12/os.py"}
        assert code or runtime <= staged
        return staged - runtime, [*calls.read_text().splitlines(), *result.stderr.splitlines()]

    return run


def compiled(calls: list[str]) -> set[str]:
    return {line.removeprefix("compile ") for line in calls if line.startswith("compile ")}


@pytest.mark.parametrize(
    ("suite", "expected"),
    [
        ("preflight", TESTS),
        ("compact-context", TESTS | {"Fixture", "CompactContext"}),
        ("ax-revisions", TESTS | DAEMON | {"Fixture", "Revisions"}),
        ("dialogs", TESTS | DAEMON | {"Fixture", "Revisions", "Dialogs"}),
        ("presence", DAEMON),
        ("", TESTS | DAEMON | {"Fixture", "Dialogs"}),
        ("all", TESTS | DAEMON | {"Fixture", "Dialogs"}),
        (
            "overlay",
            TESTS | {"sky-cua-overlay-host", "Fixture", "OverlayFixture", "OrderTrace.dylib"},
        ),
        (
            "guidance",
            TESTS | DAEMON | {"Fixture", "OverlayFixture"},
        ),
        ("compact-context ax-revisions", BOTH),
        ("compact-context,ax-revisions", BOTH),
    ],
)
def test_a_suite_stages_exactly_what_it_runs(stage, suite: str, expected: set[str]) -> None:
    staged, calls = stage(suite)
    assert staged == expected
    assert any(line.startswith("cargo build") for line in calls) == bool(DAEMON & expected)


def test_a_binary_that_cargo_confirmed_is_newer_than_its_sources(stage, tmp_path: Path) -> None:
    sources = tmp_path / "Cargo.toml"
    sources.touch()
    stage("ax-revisions")
    for name in DAEMON:
        staged = tmp_path / "target/macos-qa" / name
        assert staged.stat().st_mtime >= sources.stat().st_mtime, name


def test_an_unchanged_fixture_is_never_compiled_again(stage, tmp_path: Path) -> None:
    fixtures = {"Fixture", "CompactContext"}
    _, calls = stage("compact-context")
    assert compiled(calls) == fixtures and "rsync" in calls

    os.utime(tmp_path / "scripts/macos_qa/Fixture.swift")
    _, calls = stage("compact-context")
    assert not compiled(calls) and "rsync" not in calls

    # Another suite drops this one's binaries from the stage, not from the cache.
    staged, calls = stage("ax-revisions")
    assert compiled(calls) == {"Revisions"} and "CompactContext" not in staged
    staged, calls = stage("compact-context")
    assert not compiled(calls) and "CompactContext" in staged and "Revisions" not in staged

    with (tmp_path / "scripts/macos_qa/Fixture.swift").open("a") as source:
        source.write("// changed\n")
    assert compiled(stage("compact-context")[1]) == {"Fixture"}
    assert compiled(stage("compact-context", FAKE_TOOLCHAIN="two")[1]) == fixtures

    build = tmp_path / "scripts/macos_qa/build.sh"
    build.write_text(build.read_text().replace("-swift-version 6", "-swift-version 5"))
    assert compiled(stage("compact-context", FAKE_TOOLCHAIN="two")[1]) == {"CompactContext"}


def test_a_failed_compile_fails_the_build_and_is_retried(stage) -> None:
    _, calls = stage("compact-context", code=1, FAKE_FAIL="Fixture")
    assert "Could not compile Fixture" in calls and "broken source" in calls
    staged, calls = stage("compact-context")
    assert compiled(calls) == {"Fixture"} and "Fixture" in staged


def test_fixtures_compile_at_the_same_time(stage) -> None:
    stage("dialogs", FAKE_PARALLEL="3")


def test_the_build_knows_every_suite_the_runner_accepts(stage, tmp_path: Path) -> None:
    archive = tmp_path / "archive"
    archive.write_text("archive")
    app = tmp_path / "Test.app"
    (app / "Contents").mkdir(parents=True)
    (app / "Contents/Info.plist").write_text("")
    env = {
        "MACOS_QA_CHROMIUM_APP": str(app),
        "MACOS_QA_ELECTRON_ZIP": str(archive),
        "MACOS_QA_ARCHIVE": str(archive),
        "MACOS_QA_FENCE_BASE": str(archive),
    }
    # These need a host executable or build tools of their own.
    external = {"browse", "upgrade", "upgrade-denied", "panel-recovery"}
    suites = set(smoke.SUITES) - external - {"operator", "preview-regions"}
    staged, _ = stage(" ".join(sorted(suites)), **env)
    assert {"Chromium.tar", "Electron.zip", "sky-cua-darwin-arm64.tar.gz"} <= staged
    script = (SOURCES / "build.sh").read_text()
    assert all(re.search(rf"^ +(.+ \| )?{name}( \| .+)?\)", script, re.M) for name in external)

    # An exported browser path must not travel with a suite that never opens one.
    assert stage("compact-context", **env)[0] == TESTS | {"Fixture", "CompactContext"}

    staged_soak, _ = stage(
        "operator-soak", MACOS_QA_ARCHIVE=str(archive), MACOS_QA_SOAK_SECONDS="60"
    )
    assert staged_soak == {"Fixture", "Operator", "sky-cua-darwin-arm64.tar.gz", "soak-seconds"}
    assert (tmp_path / "target/macos-qa/soak-seconds").read_text().strip() == "60"


def test_the_build_refuses_unknown_and_incompatible_suites(stage) -> None:
    missing = stage("chromium", code=1, MACOS_QA_CHROMIUM_APP="/missing.app")[1]
    assert "MACOS_QA_CHROMIUM_APP is not an application: /missing.app" in missing
    assert "Unknown macOS QA suite: compact" in stage("ax-revisions compact", code=2)[1]
    assert any(
        "Run them without probes" in line for line in stage("preview-regions probes", code=2)[1]
    )
    assert any("Run them without probes" in line for line in stage("operator probes", code=2)[1])
    for suite, fixtures in {
        "operator": {"tests/sky-cua-service", "Fixture", "Operator"},
        "preview-regions": {"RegionStage", "RegionTransfer"},
    }.items():
        staged, calls = stage(suite)
        assert staged == TESTS | fixtures
        assert any(line.startswith("cargo nextest") and "--release" in line for line in calls)


def test_a_batch_never_tests_another_suites_archive(stage, tmp_path: Path) -> None:
    for name in ("release", "cua"):
        (tmp_path / name).write_text(name)
    env = {"MACOS_QA_CUA_ARCHIVE": str(tmp_path / "cua")}
    archive = tmp_path / "target/macos-qa/sky-cua-darwin-arm64.tar.gz"
    stage("cua cua-denied", **env)
    assert archive.read_text() == "cua"

    # These install the checkout's own build, and shortcuts installs nothing.
    for other in ("display-recovery", "shortcuts"):
        output = stage(f"cua {other}", code=2, **env)[1]
        assert any("These suites test different packages" in line for line in output)
        stage(f"cua {other}", MACOS_QA_ARCHIVE=str(tmp_path / "release"), **env)
        assert archive.read_text() == "release"


SERVER = """#!{python}
import json, os, pathlib, sys, time
assert sys.argv[1:] == ["sample-serve"]
with open("{log}", "a") as log:
    print(os.getpid(), file=log)
mode = pathlib.Path("{mode}")
for line in sys.stdin:
    if mode.exists() and mode.read_text() == "die":
        sys.exit(3)
    if mode.exists() and mode.read_text() == "hang":
        mode.unlink()
        time.sleep(30)
    reply = json.dumps({{"pid": os.getpid(), "point": line.split(), "pad": "x" * 100_000}})
    print(reply, flush=True)
"""


@pytest.fixture
def server(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Iterator[SimpleNamespace]:
    log, mode = tmp_path / "starts", tmp_path / "mode"
    fixture = tmp_path / "Fixture"
    fixture.write_text(SERVER.format(python=sys.executable, log=log, mode=mode))
    fixture.chmod(0o755)
    monkeypatch.setattr(probes, "BUILD", tmp_path)
    sampler = probes.Sampler()
    monkeypatch.setattr(probes, "SAMPLER", sampler)
    yield SimpleNamespace(sampler=sampler, mode=mode, starts=lambda: log.read_text().split())
    sampler.stop()


def test_samples_share_one_process(server: SimpleNamespace) -> None:
    assert server.sampler.child is None
    with ThreadPoolExecutor(8) as pool:
        replies = list(pool.map(lambda n: probes.sample(n, n + 0.5), range(40)))
    assert [r["point"] for r in replies] == [[str(n), str(n + 0.5)] for n in range(40)]
    assert probes.sample()["point"] == []
    assert {str(r["pid"]) for r in replies} == set(server.starts()) and len(server.starts()) == 1


def test_a_lost_sampler_is_replaced_once(server: SimpleNamespace) -> None:
    first = probes.sample()["pid"]
    server.sampler.child.kill()
    server.sampler.child.wait()
    assert probes.sample()["pid"] != first and len(server.starts()) == 2

    server.mode.write_text("die")
    with pytest.raises(subprocess.CalledProcessError) as error:
        probes.sample()
    assert error.value.returncode == 3 and len(server.starts()) == 3
    server.mode.unlink()
    assert probes.sample()


def test_a_late_reply_never_answers_the_next_request(server: SimpleNamespace) -> None:
    probes.sample()
    hung = server.sampler.child
    server.mode.write_text("hang")
    with pytest.raises(subprocess.TimeoutExpired):
        server.sampler.sample(1, 2, timeout=0.2)
    assert hung.poll() is not None
    assert probes.sample(3, 4)["point"] == ["3", "4"]


def test_the_sampler_ends_with_its_runner(server: SimpleNamespace) -> None:
    probes.sample()
    child = server.sampler.child
    server.sampler.stop()
    assert child.poll() is not None and server.sampler.child is None


BINARY = """#!{python}
import os, sys
if "--list" in sys.argv:
    print("{tests}")
    sys.exit()
print(sys.argv[1:], os.path.basename(os.getcwd()), os.environ["PROBE_INPUT"])
name = sys.argv[sys.argv.index("--exact") + 1]
print(f"test {{name}} ... ok\\n\\ntest result: ok. {passed} passed; 0 failed; 0 ignored")
sys.exit({code})
"""


@pytest.fixture
def binary(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Iterator[Callable[..., None]]:
    for folder in ("build/tests", "evidence", "crates/sky-cua-macos", "crates/sky-cua-service"):
        (tmp_path / folder).mkdir(parents=True)
    monkeypatch.setattr(probes, "BUILD", tmp_path / "build")
    monkeypatch.setattr(probes, "EVIDENCE", tmp_path / "evidence")
    monkeypatch.setattr(probes, "ROOT", tmp_path)

    def add(name: str, *tests: str, passed: int = 1, code: int = 0) -> None:
        listing = "\\n".join(f"{test}: test" for test in tests)
        path = tmp_path / "build/tests" / name
        path.write_text(
            BINARY.format(python=sys.executable, tests=listing, passed=passed, code=code)
        )
        path.chmod(0o755)

    probes.live_tests.cache_clear()
    yield add
    probes.live_tests.cache_clear()


@pytest.mark.parametrize(("shown", "ends"), [([], 6), ([(0, 3), (3.5, 8)], 14)])
def test_the_sharing_notice_may_hide_and_return(
    monkeypatch: pytest.MonkeyPatch, shown: list[tuple[float, float]], ends: float
) -> None:
    clock = 0.0

    def sleep(seconds: float) -> None:
        nonlocal clock
        clock += seconds

    def sample() -> dict[str, list[dict[str, str]]]:
        visible = any(start <= clock < end for start, end in shown)
        return {"windows": [{"owner": "SSMenuAgent"}] if visible else []}

    monkeypatch.setattr(probes, "time", SimpleNamespace(monotonic=lambda: clock, sleep=sleep))
    monkeypatch.setattr(probes, "sample", sample)
    probes.let_sharing_notice_pass()
    assert clock == pytest.approx(ends, abs=0.2)


def test_a_sharing_notice_that_stays_is_an_error(monkeypatch: pytest.MonkeyPatch) -> None:
    ticks = iter(range(100))
    monkeypatch.setattr(
        probes, "time", SimpleNamespace(monotonic=lambda: next(ticks), sleep=lambda _: None)
    )
    monkeypatch.setattr(probes, "sample", lambda: {"windows": [{"owner": "SSMenuAgent"}]})
    with pytest.raises(AssertionError, match="stayed"):
        probes.let_sharing_notice_pass()


def test_covered_waits_for_cover_window_order(monkeypatch: pytest.MonkeyPatch) -> None:
    samples = iter(
        [
            {
                "front": 20,
                "windows": [
                    {"id": 100, "pid": 10, "layer": 0},
                    {"id": 200, "pid": 20, "layer": 0},
                    {"id": 99, "pid": 10, "layer": 0},
                ],
            },
            {
                "front": 20,
                "windows": [
                    {"id": 200, "pid": 20, "layer": 0},
                    {"id": 100, "pid": 10, "layer": 0},
                    {"id": 99, "pid": 10, "layer": 0},
                ],
            },
        ]
    )
    captured: list[str] = []
    clock = 0.0

    def sleep(seconds: float) -> None:
        nonlocal clock
        clock += seconds

    def stop_at_capture(_cell: object, label: str) -> dict[str, object]:
        captured.append(label)
        raise RuntimeError("reached capture")

    monkeypatch.setattr(probes, "time", SimpleNamespace(monotonic=lambda: clock, sleep=sleep))
    monkeypatch.setattr(cua, "sample", lambda *_args: next(samples))
    monkeypatch.setattr(cua, "capture", stop_at_capture)
    with pytest.raises(RuntimeError, match="reached capture"):
        cua.covered(lambda *_args, **_kwargs: None, pid=10, cover=20, owner=100, sibling=99)
    assert captured == ["keyboard"]
    assert clock == pytest.approx(0.05)


def test_a_probe_runs_one_exact_test_in_its_package(binary: Callable[..., None]) -> None:
    binary("sky-cua-macos", "ax::live_tests::live_ax", "ax::live_ax_walk", "ax::unrelated")
    binary("sky-cua-service", "daemon::live_preview_authority")
    output = probes.probe("ax", PROBE_INPUT="given")
    assert output == (probes.EVIDENCE / "live_ax.log").read_text()
    expected = ["--exact", "ax::live_tests::live_ax", "--ignored", "--nocapture"]
    assert output.splitlines()[0] == f"{expected} sky-cua-macos given"
    assert "sky-cua-service given" in probes.probe("preview_authority", PROBE_INPUT="given")
    assert set(probes.probe_digests()) == {"sky-cua-macos", "sky-cua-service"}
    with pytest.raises(KeyError):
        probes.probe("ax_wal", PROBE_INPUT="given")


def test_a_probe_that_fails_or_runs_nothing_is_an_error(binary: Callable[..., None]) -> None:
    binary("sky-cua-macos", "ax::live_ax", passed=0)
    with pytest.raises(AssertionError, match="did not run"):
        probes.probe("ax", PROBE_INPUT="")
    binary("sky-cua-macos", "ax::live_ax", code=101)
    with pytest.raises(subprocess.CalledProcessError):
        probes.probe("ax", PROBE_INPUT="")


def test_two_tests_cannot_answer_to_one_probe(binary: Callable[..., None]) -> None:
    binary("sky-cua-macos", "ax::live_ax")
    binary("sky-cua-service", "daemon::live_ax")
    with pytest.raises(AssertionError, match="Two live tests"):
        probes.live_tests()


@pytest.mark.parametrize(
    ("argv", "suites"),
    [
        ([], ["all"]),
        (["dialogs"], ["dialogs"]),
        (["compact-context", "ax-revisions"], ["compact-context", "ax-revisions"]),
        (["compact-context ax-revisions"], ["compact-context", "ax-revisions"]),
        (["dialogs,probes", "dialogs"], ["dialogs", "probes"]),
        (["cua-screen-only", "--steal-focus"], ["cua-screen-only"]),
        (["display-recovery", "--manual-lock"], ["display-recovery"]),
        (["panel-recovery", "--phase", "primary"], ["panel-recovery"]),
        (["effects", "--block", "1", "--paired", "--trace-stages"], ["effects"]),
        (["sequence", "--repetitions", "5"], ["sequence"]),
        (["appshot-fence", "--repetitions", "5"], ["appshot-fence"]),
        (["operator-soak"], ["operator-soak"]),
        (["operator-soak", "--duration-seconds", "60"], ["operator-soak"]),
        (["upgrade-continuity", "--continuity-phase", "pre-consent"], ["upgrade-continuity"]),
    ],
)
def test_suites_are_selected_in_order(argv: list[str], suites: list[str]) -> None:
    assert smoke.parse(argv).suites == suites


@pytest.mark.parametrize(
    ("argv", "message"),
    [
        (["dialogs", "typo"], "unknown suite 'typo'"),
        (["dialogs", "--steal-focus"], "requires cua-screen-only"),
        (["dialogs", "--manual-lock"], "requires display-recovery"),
        (["dialogs", "--phase", "primary"], "requires panel-recovery"),
        (["sequence", "--repetitions", "0"], "one warm repetition"),
        (["appshot-fence", "--repetitions", "0"], "one warm repetition"),
        (["dialogs", "effects", "--block", "-1"], "nonnegative block"),
        (["dialogs", "--duration-seconds", "60"], "requires operator-soak"),
        (["operator-soak", "--duration-seconds", "5"], "at least 10"),
        (["upgrade-continuity"], "requires --continuity-phase"),
        (["dialogs", "--continuity-phase", "verify-a"], "requires upgrade-continuity"),
    ],
)
def test_bad_selections_stop_before_any_suite(
    argv: list[str], message: str, capsys: pytest.CaptureFixture[str]
) -> None:
    with pytest.raises(SystemExit) as error:
        smoke.parse(argv)
    assert error.value.code == 2 and message in capsys.readouterr().err


@pytest.fixture
def guest(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """main() as the guest runs it, in a synthetic run folder."""
    monkeypatch.setenv("SKY_BOX", "1")
    monkeypatch.setenv("SKY_BOX_RUN_ID", "run")
    monkeypatch.setattr(smoke, "ROOT", Path("/Users/admin/sky-box/run"))
    monkeypatch.setattr(smoke, "EVIDENCE", tmp_path / "evidence")
    return tmp_path / "evidence"


def test_a_batch_runs_every_suite_and_keeps_its_evidence_apart(
    guest: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    def run(suite: str, _args: argparse.Namespace) -> None:
        assert not (guest / "results.json").exists(), "evidence of an earlier suite"
        (guest / "results.json").write_text(suite)
        (guest / "captures").mkdir()
        # Both outlive the suite that filled them.
        assert not background_only.report.results and not presence.steps
        background_only.report.results[suite] = "FAIL"
        presence.steps.append({"step": suite})
        if suite == "dialogs":
            sys.exit(1)
        if suite == "probes":
            raise TimeoutError("no window")

    monkeypatch.setattr(smoke, "run_suite", run)
    suites = ["compact-context", "dialogs", "probes", "ax-revisions"]
    monkeypatch.setattr(sys, "argv", ["smoke", *suites])
    with pytest.raises(SystemExit, match="Failed suites: dialogs, probes"):
        smoke.main()

    results = json.loads((guest / "suites.json").read_text())
    assert {suite: r["status"] for suite, r in results.items()} == {
        "compact-context": "PASS",
        "dialogs": "FAIL 1",
        "probes": "FAIL no window",
        "ax-revisions": "PASS",
    }
    assert {p.name for p in guest.iterdir()} == {*suites, "suites.json"}
    for suite in suites:
        assert (guest / suite / "results.json").read_text() == suite
        assert (guest / suite / "captures").is_dir()
    assert "TimeoutError: no window" in (guest / "probes/suite.error").read_text()

    shutil.rmtree(guest)
    monkeypatch.setattr(sys, "argv", ["smoke", "compact-context", "ax-revisions"])
    smoke.main()


def test_one_suite_keeps_the_flat_evidence_layout(
    guest: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(sys, "argv", ["smoke", "dialogs"])
    monkeypatch.setattr(
        smoke, "run_suite", lambda suite, _args: (guest / "results.json").write_text(suite)
    )
    smoke.main()
    assert [p.name for p in guest.iterdir()] == ["results.json"]


def test_a_batch_reads_the_grants_once(monkeypatch: pytest.MonkeyPatch) -> None:
    calls: list[str] = []

    def probe(name: str) -> str:
        calls.append(name)
        return "accessibility: true\nscreen_capture: false\npost_event: true"

    monkeypatch.setattr(smoke, "probe", probe)
    smoke.missing_grants.cache_clear()
    try:
        assert smoke.missing_grants() == smoke.missing_grants() == {"screen_capture"}
    finally:
        smoke.missing_grants.cache_clear()
    assert calls == ["status_reads_without_prompting"]
