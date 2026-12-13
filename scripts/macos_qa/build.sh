#!/bin/bash
set -euo pipefail

stage=target/macos-qa
mkdir -p "$stage/bin" "$stage/lib"
if [[ ${MACOS_QA_SUITE:-} != browse ]]; then
    cargo nextest archive --locked -p sky-cua-macos --lib --archive-file "$stage/probes.tar.zst"
    cp "${CARGO_HOME:-$HOME/.cargo}/bin/cargo-nextest" "$stage/cargo-nextest"
    cargo build --locked -p sky-cua-client -p sky-cua-service -p sky-cua-overlay-host
    cp target/debug/sky-cua-{client,service,overlay-host} "$stage/"
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Fixture.swift -o "$stage/Fixture"
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Shortcuts.swift -o "$stage/Shortcuts"
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Dialogs.swift -o "$stage/Dialogs"
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/OverlayFixture.swift -o "$stage/OverlayFixture"
    xcrun clang -target arm64-apple-macosx14.0 -dynamiclib -fobjc-arc -framework AppKit \
        scripts/macos_qa/OrderTrace.m -o "$stage/OrderTrace.dylib"
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/ScrollFixture.swift -o "$stage/ScrollFixture"
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/LaunchFixture.swift -o "$stage/LaunchFixture"
fi

# The guest's Command Line Tools Python is too old for the shared MCP harness.
python=$(uv python find --managed-python 3.12)
cp "$python" "$stage/bin/python3.12"
rsync -a --delete --exclude=site-packages --exclude=__pycache__ \
    "$(dirname "$python")/../lib/python3.12" "$stage/lib/"

# Only the requested, self-contained application runtimes travel to the VM.
rm -f "$stage/Chromium.tar" "$stage/Electron.zip" "$stage/sky-cua-darwin-arm64.tar.gz"
if [[ ${MACOS_QA_SUITE:-} == browse ]]; then
    : "${MACOS_QA_CHROMIUM_APP:?Set the Chrome for Testing application path}"
    : "${MACOS_QA_BROWSE_EXTENSION:?Set the official unpacked Browse extension path}"
    browse=${MACOS_QA_BROWSE_BINARY:-$(command -v browse || true)}
    if [[ ! -x "$browse" ]] || ! /usr/bin/lipo -verify_arch arm64 "$browse" 2>/dev/null; then
        echo "Set MACOS_QA_BROWSE_BINARY to the standalone arm64 Browse executable. The npm launcher depends on files outside the guest." >&2
        exit 1
    fi
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/BrowseToolbar.swift -o "$stage/BrowseToolbar"
    if [[ -n ${MACOS_QA_PREVIOUS_ARCHIVE:-} ]]; then
        cp "$MACOS_QA_PREVIOUS_ARCHIVE" "$stage/previous.tar.gz"
    else
        rm -f "$stage/previous.tar.gz"
    fi
    if [[ -n ${MACOS_QA_BRAVE_APP:-} ]]; then
        [[ -x "$MACOS_QA_BRAVE_APP/Contents/MacOS/Brave Browser" ]]
        COPYFILE_DISABLE=1 tar -cf "$stage/Brave.tar" -C "$(dirname "$MACOS_QA_BRAVE_APP")" "$(basename "$MACOS_QA_BRAVE_APP")"
    else
        rm -f "$stage/Brave.tar"
    fi
    cp "$browse" "$stage/bin/browse"
    COPYFILE_DISABLE=1 tar -cf "$stage/Browse.tar" -C "$MACOS_QA_BROWSE_EXTENSION" .
fi
if [[ ${MACOS_QA_SUITE:-} =~ ^(packaging|browse|launch|cua|cua-denied|cua-screen-only)$ ]]; then
    if [[ ${MACOS_QA_SUITE:-} == browse && -n ${MACOS_QA_BROWSE_ARCHIVE:-} ]]; then
        cp "$MACOS_QA_BROWSE_ARCHIVE" "$stage/sky-cua-darwin-arm64.tar.gz"
    elif [[ ${MACOS_QA_SUITE:-} == cua* && -n ${MACOS_QA_CUA_ARCHIVE:-} ]]; then
        cp "$MACOS_QA_CUA_ARCHIVE" "$stage/sky-cua-darwin-arm64.tar.gz"
    else
        SKY_CUA_MACOS_SIGNING_IDENTITY=- "$python" install.py build
        cp dist/sky-cua-darwin-arm64.tar.gz "$stage/"
    fi
fi
if [[ -n ${MACOS_QA_CHROMIUM_APP:-} ]]; then
    [[ "$MACOS_QA_CHROMIUM_APP" == *.app && -f "$MACOS_QA_CHROMIUM_APP/Contents/Info.plist" ]]
    COPYFILE_DISABLE=1 tar -cf "$stage/Chromium.tar" -C "$(dirname "$MACOS_QA_CHROMIUM_APP")" "$(basename "$MACOS_QA_CHROMIUM_APP")"
fi
if [[ -n ${MACOS_QA_ELECTRON_ZIP:-} ]]; then
    cp "$MACOS_QA_ELECTRON_ZIP" "$stage/Electron.zip"
fi
