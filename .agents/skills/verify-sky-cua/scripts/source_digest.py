"""Fingerprint and stage the same Linux build inputs, including embedded files."""

import hashlib
import subprocess
import sys
from pathlib import Path

INPUTS = (
    "Cargo.lock",
    "Cargo.toml",
    "rust-toolchain.toml",
    ".cargo",
    "crates",
    "resources",
    "packages/browser-use/fixtures",
)


def digest(root: Path, *, synced: bool = False) -> str:
    allowed = None
    if synced:
        files = subprocess.check_output(
            ["git", "ls-files", "-coz", "--exclude-standard", "--", *INPUTS], cwd=root
        )
        allowed = set(files.split(b"\0"))
    result = hashlib.sha256()
    for name in INPUTS:
        base = root / name
        for path in sorted(base.rglob("*")) if base.is_dir() else [base]:
            if allowed is not None and bytes(path.relative_to(root)) not in allowed:
                continue
            if "__pycache__" in path.parts:
                continue
            if path.is_symlink():
                raise ValueError(f"unsupported build input symlink: {path}")
            if path.is_file():
                result.update(bytes(path.relative_to(root)) + b"\0")
                result.update(hashlib.sha256(path.read_bytes()).digest())
    return result.hexdigest()


if __name__ == "__main__":
    if sys.argv[2:] == ["--synced"]:
        print(digest(Path(sys.argv[1]), synced=True))
    elif len(sys.argv) == 3:
        subprocess.run(
            [
                "rsync",
                "-rc",
                "--delete",
                "--exclude=__pycache__/",
                "--relative",
                *INPUTS,
                sys.argv[2],
            ],
            cwd=sys.argv[1],
            check=True,
        )
    else:
        print(digest(Path(sys.argv[1])))
