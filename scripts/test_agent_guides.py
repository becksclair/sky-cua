"""Detect broken links in project docs and stale repository paths in agent guides."""

from __future__ import annotations

import re
import subprocess
from pathlib import Path

from verify_lanes import lanes_for

REPO_ROOT = Path(__file__).resolve().parents[1]

# A backticked token is treated as a repository path when it starts with one
# of these prefixes, or contains a slash and ends with a source/doc extension.
PATH_PREFIXES = (
    "crates/",
    "scripts/",
    "docs/",
    "src/",
    "resources/",
    "skills/",
    "android/",
    "plans/",
    "runtime/",
    "packages/",
    ".config/",
    "bin/",
    ".github/",
)
PATH_EXTENSIONS = (".rs", ".py", ".md", ".kt", ".ts", ".json", ".toml", ".yml", ".yaml", ".service")
TOKEN_RE = re.compile(r"`([^`\s]+)`")
SAFE_TOKEN_RE = re.compile(r"^[A-Za-z0-9_./-]+$")
LOCATION_SUFFIX_RE = re.compile(r"[:#].*$")
LINK_RE = re.compile(r"\]\(([^)\s]+)\)")


def tracked_agent_guides() -> list[Path]:
    output = subprocess.run(
        [
            "git",
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            "AGENTS.md",
            "*/AGENTS.md",
        ],
        cwd=REPO_ROOT,
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    return sorted(
        {REPO_ROOT / line for line in output.splitlines() if line and (REPO_ROOT / line).is_file()}
    )


def looks_like_repo_path(token: str) -> bool:
    if "..." in token or not SAFE_TOKEN_RE.match(token):
        return False
    return token.startswith(PATH_PREFIXES) or ("/" in token and token.endswith(PATH_EXTENSIONS))


def search_roots(guide: Path) -> list[Path]:
    guide_dir = guide.parent
    return [REPO_ROOT, guide_dir, *(child for child in guide_dir.iterdir() if child.is_dir())]


def is_local_link(target: str) -> bool:
    return (
        not target.startswith(("#", "/"))
        and "://" not in target
        and not target.startswith("mailto:")
    )


def stale_path_citations() -> list[str]:
    stale: list[str] = []
    for guide in tracked_agent_guides():
        roots = search_roots(guide)
        location = guide.relative_to(REPO_ROOT)
        for line_number, line in enumerate(guide.read_text(encoding="utf-8").splitlines(), 1):
            for match in TOKEN_RE.finditer(line):
                token = LOCATION_SUFFIX_RE.sub("", match.group(1))
                if looks_like_repo_path(token) and not any(
                    (root / token).exists() for root in roots
                ):
                    stale.append(f"{location}:{line_number}: `{token}`")
    return stale


def test_local_document_links() -> None:
    guides = set(tracked_agent_guides())
    assert REPO_ROOT / "AGENTS.md" in guides
    assert (REPO_ROOT / "AGENTS.md").read_text().strip()
    assert (REPO_ROOT / "CLAUDE.md").samefile(REPO_ROOT / "AGENTS.md")
    for folder in ("docs", "plans"):
        guides.update((REPO_ROOT / folder).rglob("*.md"))
    targets: set[str] = set()
    for guide in guides | set(REPO_ROOT.glob("*.md")):
        for link in LINK_RE.findall(guide.read_text()):
            target = link.split("#", 1)[0]
            if target and is_local_link(target):
                path = (guide.parent / target).resolve()
                assert path.exists(), (guide, link)
                targets.add(str(path.relative_to(REPO_ROOT)))

    # A local build or evidence directory can mask broken links in a clean checkout.
    ignored = subprocess.run(
        ["git", "check-ignore", "--stdin"],
        cwd=REPO_ROOT,
        input="".join(f"{target}\n" for target in sorted(targets)),
        capture_output=True,
        text=True,
    )
    assert ignored.returncode == 1, ignored.stdout or ignored.stderr

    # Without this, a change that deletes a linked file would not run this test.
    files = [target for target in targets if (REPO_ROOT / target).is_file()]
    missed = [target for target in files if "python" not in lanes_for([target])]
    assert not missed, f"add these to the Python lane in scripts/verify_lanes.py: {missed}"


def test_agent_guide_paths_exist() -> None:
    stale = stale_path_citations()
    assert not stale, "AGENTS.md cites paths that do not exist:\n" + "\n".join(stale)
