#!/bin/bash
set -euo pipefail

stage=target/macos-qa
mkdir -p "$stage/bin" "$stage/lib"
suite=${MACOS_QA_SUITE:-}
if [[ $suite == native-timing ]]; then
    : "${MACOS_QA_CHROMIUM_APP:?Set the Brave application path}"
    : "${MACOS_QA_ELECTRON_ZIP:?Set the Electron archive path}"
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Timing.swift -o "$stage/Timing"
fi
if [[ $suite == preview ]]; then
    cargo nextest archive --locked -p sky-cua-macos -p sky-cua-service --lib --bin sky-cua-service --archive-file "$stage/probes.tar.zst"
    cp "${CARGO_HOME:-$HOME/.cargo}/bin/cargo-nextest" "$stage/cargo-nextest"
    cargo build --locked -p sky-cua-overlay-host
    cp target/debug/sky-cua-overlay-host "$stage/"
    for fixture in ExclusionFixture OverlayFixture; do
        xcrun swiftc -target arm64-apple-macosx14.0 "scripts/macos_qa/$fixture.swift" -o "$stage/$fixture"
    done
elif [[ $suite == preview-regions ]]; then
    # Encoding time is part of the measurement.
    cargo nextest archive --locked --release -p sky-cua-macos --lib --archive-file "$stage/probes.tar.zst"
    cp "${CARGO_HOME:-$HOME/.cargo}/bin/cargo-nextest" "$stage/cargo-nextest"
    for fixture in RegionStage RegionTransfer; do
        xcrun swiftc -O -target arm64-apple-macosx14.0 "scripts/macos_qa/$fixture.swift" -o "$stage/$fixture"
    done
elif [[ $suite == appshot-fence ]]; then
    : "${MACOS_QA_FENCE_BASE:?Set the archive to compare latency with}"
    cargo nextest archive --locked -p sky-cua-macos -p sky-cua-service --lib --bin sky-cua-service --archive-file "$stage/probes.tar.zst"
    cp "${CARGO_HOME:-$HOME/.cargo}/bin/cargo-nextest" "$stage/cargo-nextest"
    xcrun swiftc -swift-version 6 -target arm64-apple-macosx14.0 scripts/macos_qa/Fence.swift -o "$stage/Fence"
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Fixture.swift -o "$stage/Fixture"
elif [[ $suite == operator ]]; then
    # The times that the trial records include reading and encoding.
    cargo nextest archive --locked --release -p sky-cua-macos -p sky-cua-service --lib --bin sky-cua-service --archive-file "$stage/probes.tar.zst"
    cp "${CARGO_HOME:-$HOME/.cargo}/bin/cargo-nextest" "$stage/cargo-nextest"
    for fixture in Fixture Operator; do
        xcrun swiftc -target arm64-apple-macosx14.0 "scripts/macos_qa/$fixture.swift" -o "$stage/$fixture"
    done
elif [[ $suite == cross-drag ]]; then
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/CrossDrag.swift -o "$stage/CrossDrag"
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Fixture.swift -o "$stage/Fixture"
elif [[ $suite == indexed || $suite == background_only || $suite == background_editor || $suite == background_typing || $suite == background_web || $suite == background_pointer ]]; then
    if [[ $suite == indexed ]]; then
        xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Indexed.swift -o "$stage/Indexed"
    fi
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Fixture.swift -o "$stage/Fixture"
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Background.swift -o "$stage/Background"
    if [[ $suite == background_editor || $suite == background_typing ]]; then
        xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Shortcuts.swift -o "$stage/Shortcuts"
    fi
elif [[ $suite == upgrade* || $suite == cua* || $suite == gestures ]]; then
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Fixture.swift -o "$stage/Fixture"
    if [[ $suite == gestures ]]; then
        : "${MACOS_QA_CHROMIUM_APP:?Set the Brave application path}"
        : "${MACOS_QA_ELECTRON_ZIP:?Set the Electron archive path}"
        xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Gestures.swift -o "$stage/Gestures"
    fi
elif [[ $suite == sequence ]]; then
    : "${MACOS_QA_ARCHIVE:?Pin the desktop archive for sequence replay}"
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Fixture.swift -o "$stage/Fixture"
    xcrun swiftc -target arm64-apple-macosx14.0 -D KEYPAD scripts/macos_qa/Sequence.swift -o "$stage/Keypad"
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/Sequence.swift -o "$stage/ReadingList"
    xcrun clang -target arm64-apple-macosx14.0 -fobjc-arc -framework AppKit \
        scripts/macos_qa/VirtualDisplay.m -o "$stage/VirtualDisplay"
elif [[ $suite == effects || $suite == checked-effects ]]; then
    : "${MACOS_QA_ARCHIVE:?Pin the desktop archive for effect replay}"
    for fixture in Fixture Effects; do
        xcrun swiftc -target arm64-apple-macosx14.0 "scripts/macos_qa/$fixture.swift" -o "$stage/$fixture"
    done
elif [[ $suite == display-recovery ]]; then
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/DisplayRecovery.swift -o "$stage/DisplayRecovery"
elif [[ $suite == signed-observation ]]; then
    cp scripts/macos_qa/Fixture.swift "$stage/main.swift"
    xcrun swiftc -target arm64-apple-macosx14.0 -D SIGNED_OBSERVATION "$stage/main.swift" \
        scripts/macos_qa/SignedObservation.swift -o "$stage/SignedObservation"
elif [[ $suite == exclusion ]]; then
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/ExclusionFixture.swift -o "$stage/ExclusionFixture"
elif [[ $suite != browse && $suite != packaging && $suite != panel-recovery ]]; then
    if [[ $suite == ax-revisions || $suite == dialogs ]]; then
        xcrun swiftc -swift-version 6 -target arm64-apple-macosx14.0 scripts/macos_qa/Revisions.swift -o "$stage/Revisions"
    fi
    if [[ $suite == compact-context ]]; then
        xcrun swiftc -swift-version 6 -target arm64-apple-macosx14.0 scripts/macos_qa/CompactContext.swift -o "$stage/CompactContext"
    fi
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
    xcrun swiftc -target arm64-apple-macosx14.0 scripts/macos_qa/ColdCover.swift -o "$stage/ColdCover"
fi

# The guest's Command Line Tools Python is too old for the shared MCP harness.
python=$(uv python find --managed-python 3.12)
cp "$python" "$stage/bin/python3.12"
rsync -a --delete --exclude=site-packages --exclude=__pycache__ \
    "$(dirname "$python")/../lib/python3.12" "$stage/lib/"

# Only the requested, self-contained application runtimes travel to the VM.
rm -f "$stage/Chromium.tar" "$stage/Electron.zip" "$stage/sky-cua-darwin-arm64.tar.gz" "$stage/fence-base.tar.gz"
if [[ $suite == appshot-fence ]]; then
    cp "$MACOS_QA_FENCE_BASE" "$stage/fence-base.tar.gz"
fi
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
rm -f "$stage/bin/codex" "$stage/node-only.tar.gz"
if [[ $suite == upgrade* ]]; then
    codex=${MACOS_QA_CODEX_BINARY:-$(command -v codex)}
    /usr/bin/lipo -verify_arch arm64 "$codex"
    cp -L "$codex" "$stage/bin/codex"
fi
if [[ $suite == upgrade-denied || ( $suite == browse && -n ${MACOS_QA_NODE_ONLY:-} ) ]]; then
    cp "${MACOS_QA_NODE_ONLY:?Set the #112 component archive}" "$stage/node-only.tar.gz"
fi
if [[ $suite == indexed || $suite == background_only || $suite == background_editor || $suite == background_typing || $suite == background_web || $suite == background_pointer ]] ||
   [[ $suite == shortcuts && -n ${MACOS_QA_ARCHIVE:-} ]] ||
   [[ $suite =~ ^(packaging|appshot-fence|browse|launch|dialogs-installed|cua|cua-cancellation|cua-denied|cua-screen-only|gestures|cross-drag|display-recovery|signed-observation|exclusion|effects|checked-effects|sequence|upgrade|upgrade-denied)$ ]]; then
    archive=${MACOS_QA_ARCHIVE:-}
    if [[ -z $archive && $suite == browse ]]; then
        archive=${MACOS_QA_BROWSE_ARCHIVE:-}
    elif [[ -z $archive && $suite == cua* ]]; then
        archive=${MACOS_QA_CUA_ARCHIVE:-}
    fi
    if [[ -z $archive ]]; then
        SKY_CUA_MACOS_SIGNING_IDENTITY=- "$python" install.py build
        archive=dist/sky-cua-darwin-arm64.tar.gz
    fi
    cp "$archive" "$stage/sky-cua-darwin-arm64.tar.gz"
fi
if [[ -n ${MACOS_QA_CHROMIUM_APP:-} ]]; then
    [[ "$MACOS_QA_CHROMIUM_APP" == *.app && -f "$MACOS_QA_CHROMIUM_APP/Contents/Info.plist" ]]
    COPYFILE_DISABLE=1 tar -cf "$stage/Chromium.tar" -C "$(dirname "$MACOS_QA_CHROMIUM_APP")" "$(basename "$MACOS_QA_CHROMIUM_APP")"
fi
if [[ -n ${MACOS_QA_ELECTRON_ZIP:-} ]]; then
    cp "$MACOS_QA_ELECTRON_ZIP" "$stage/Electron.zip"
fi
if [[ $suite == panel-recovery ]]; then
    panel="$stage/panel-recovery"
    rm -rf "$panel"
    PYTHONPATH=scripts "$python" -B -m macos_qa.panel_recovery build --tools "$panel"
    xcrun clang -target arm64-apple-macosx14.0 -fobjc-arc -framework AppKit \
        scripts/macos_qa/VirtualDisplay.m -o "$panel/VirtualDisplay"
    # A release host accepts the order trace, so an archive is tested as shipped.
    if [[ -n ${MACOS_QA_ARCHIVE:-} ]]; then
        tar -xzf "$MACOS_QA_ARCHIVE" -C "$panel" --strip-components 4 \
            sky-cua-darwin-arm64/bin/runtimes/darwin-arm64/sky-cua-overlay-host
    else
        cargo build --release --locked -p sky-cua-overlay-host
        cp target/release/sky-cua-overlay-host "$panel/"
    fi
fi
