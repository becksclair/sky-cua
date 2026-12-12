"""Check the shared wire constants even on hosts without the Android toolchain."""

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PHONE = ROOT / "crates/sky-cua-service/src/phone"
ANDROID = ROOT / "android/phone-companion/app/src/main/java/com/skycua/phonecompanion"


def test_companion_protocol_versions() -> None:
    rust = (ROOT / "crates/sky-cua-platform/src/model/phone_direct.rs").read_text()
    kotlin = (ANDROID / "direct/Auth.kt").read_text()
    assert re.findall(r'const PHONE_CONTROL_PROTOCOL_V2: &str = "([^"]+)"', rust) == [
        "phone-control.v2"
    ]
    assert re.findall(r'const val PHONE_CONTROL_PROTOCOL = "([^"]+)"', kotlin) == [
        "phone-control.v2"
    ]

    envelope = (PHONE / "protocol/mod.rs").read_text()
    dispatcher = (ANDROID / "protocol/Protocol.kt").read_text()
    assert re.findall(r"const PROTOCOL_VERSION: u32 = (\d+)", envelope) == ["1"]
    assert re.findall(r"const val VERSION: Long = (\d+)", dispatcher) == ["1"]


def test_companion_methods_and_errors() -> None:
    rust = (PHONE / "protocol/mod.rs").read_text()
    kotlin = (ANDROID / "protocol/Protocol.kt").read_text()

    def rust_constants(module: str) -> dict[str, str]:
        body = rust.split(f"mod {module} {{", 1)[1].split("\n}", 1)[0]
        return dict(re.findall(r'const (\w+): &str = "([^"]+)"', body))

    def android_constants(obj: str) -> dict[str, str]:
        body = kotlin.split(f"object {obj} {{", 1)[1].split("\n    }", 1)[0]
        return dict(re.findall(r'const val (\w+) = "([^"]+)"', body))

    errors = rust_constants("error_codes")
    assert errors and errors == android_constants("ErrorCodes")

    # The companion also handles direct-only methods. Check the names the host
    # actually dispatches, excluding unused constants from the retired client.
    methods = rust_constants("methods")
    android_methods = android_constants("Methods")
    dispatched = {
        name
        for path in (PHONE / "manager").rglob("*.rs")
        for name in re.findall(r"\bmethods::([A-Z_]+)", path.read_text())
    }
    assert dispatched
    for name in dispatched:
        assert methods[name] == android_methods[name], name
