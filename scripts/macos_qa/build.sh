#!/bin/bash
set -euo pipefail

stage=target/macos-qa
mkdir -p "$stage/bin" "$stage/lib"
cargo nextest archive --locked -p sky-cua-macos --lib --archive-file "$stage/probes.tar.zst"
cp "${CARGO_HOME:-$HOME/.cargo}/bin/cargo-nextest" "$stage/cargo-nextest"
cargo build --locked -p sky-cua-client -p sky-cua-service -p sky-cua-overlay-host
cp target/debug/sky-cua-{client,service,overlay-host} "$stage/"
xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Fixture.swift -o "$stage/Fixture"
xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Dialogs.swift -o "$stage/Dialogs"
xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/OverlayFixture.swift -o "$stage/OverlayFixture"
xcrun clang -target arm64-apple-macosx14.0 -dynamiclib -fobjc-arc -framework AppKit \
    scripts/macos_qa/OrderTrace.m -o "$stage/OrderTrace.dylib"
xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/ScrollFixture.swift -o "$stage/ScrollFixture"

# The guest's Command Line Tools Python is too old for the shared MCP harness.
python=$(uv python find --managed-python 3.12)
cp "$python" "$stage/bin/python3.12"
rsync -a --delete --exclude=site-packages --exclude=__pycache__ \
    "$(dirname "$python")/../lib/python3.12" "$stage/lib/"

# Only the requested, self-contained application runtimes travel to the VM.
rm -f "$stage/Chromium.tar" "$stage/Electron.zip" "$stage/sky-cua-darwin-arm64.tar.gz"
if [[ ${MACOS_QA_SUITE:-} == packaging ]]; then
    SKY_CUA_MACOS_SIGNING_IDENTITY=- "$python" install.py build
    cp dist/sky-cua-darwin-arm64.tar.gz "$stage/"
fi
if [[ -n ${MACOS_QA_CHROMIUM_APP:-} ]]; then
    [[ "$MACOS_QA_CHROMIUM_APP" == *.app && -f "$MACOS_QA_CHROMIUM_APP/Contents/Info.plist" ]]
    COPYFILE_DISABLE=1 tar -cf "$stage/Chromium.tar" -C "$(dirname "$MACOS_QA_CHROMIUM_APP")" "$(basename "$MACOS_QA_CHROMIUM_APP")"
fi
if [[ -n ${MACOS_QA_ELECTRON_ZIP:-} ]]; then
    cp "$MACOS_QA_ELECTRON_ZIP" "$stage/Electron.zip"
fi
