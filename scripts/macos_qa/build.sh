#!/bin/bash
# Builds and stages exactly what the selected suites run. MACOS_QA_SUITE takes one
# or more suites separated by spaces or commas and defaults to "all".
set -euo pipefail

# The bash that macOS ships ignores a failed [[ ]] or (( )) under "set -e".
fail() {
    echo "$1" >&2
    exit "${2:-1}"
}

stage=target/macos-qa
# Compiled fixtures survive a change of suite here. Only $stage travels to the guest.
cache=target/macos-qa-cache
mkdir -p "$stage/bin" "$stage/lib" "$cache"

read -r -a suites <<<"$(tr ',\n\t' '   ' <<<"${MACOS_QA_SUITE:-}")"
((${#suites[@]})) || suites=(all)

selected() {
    local suite name
    for suite in "${suites[@]}"; do
        for name; do
            [[ $suite != "$name" ]] || return 0
        done
    done
    return 1
}

# The release archive a suite names. An empty answer means one built from this checkout.
archive_for() {
    local archive=
    case $1 in
        browse) archive=${MACOS_QA_BROWSE_ARCHIVE:-} ;;
        cua | cua-cancellation | cua-denied | cua-screen-only) archive=${MACOS_QA_CUA_ARCHIVE:-} ;;
    esac
    echo "${MACOS_QA_ARCHIVE:-$archive}"
}

needs=" "
need() {
    local name
    for name; do
        if [[ $name == archive ]]; then archives+=("$(archive_for "$suite")"); fi
        needed "$name" || needs+="$name "
    done
}
needed() { [[ $needs == *" $1 "* ]]; }

# These time the code in their test binaries, so they need a release build of it.
if selected operator preview-regions; then
    for suite in "${suites[@]}"; do
        [[ $suite == operator || $suite == preview-regions ]] ||
            fail "operator and preview-regions measure a release build. Run them without $suite." 2
    done
fi

# Suites that drive the desktop through a private daemon rather than an archive.
daemon=(sky-cua-client sky-cua-service sky-cua-overlay-host)
for suite in "${suites[@]}"; do
    case $suite in
        preflight) need tests ;;
        sampler) need tests Fixture VirtualDisplay ;;
        probes | takeover) need tests Fixture ;;
        compact-context) need tests Fixture CompactContext ;;
        ax-revisions) need tests "${daemon[@]}" Fixture Revisions ;;
        dialogs) need tests "${daemon[@]}" Fixture Revisions Dialogs ;;
        dialogs-installed) need tests archive Fixture Dialogs ;;
        appshot) need tests "${daemon[@]}" Fixture Dialogs ;;
        observation | native) need tests "${daemon[@]}" Fixture ;;
        engines | chromium | electron) need tests "${daemon[@]}" Fixture engines ;;
        all) need tests "${daemon[@]}" Fixture Dialogs engines ;;
        overlay) need tests sky-cua-overlay-host Fixture OverlayFixture OrderTrace.dylib ;;
        guidance) need tests "${daemon[@]}" Fixture OverlayFixture ;;
        menu) need tests "${daemon[@]}" Fixture OverlayFixture ;;
        cold) need tests "${daemon[@]}" Fixture ColdCover engines ;;
        scroll) need tests "${daemon[@]}" Fixture ScrollFixture engines ;;
        shortcuts)
            # It checks the installed package whenever an archive is staged.
            need tests Fixture Shortcuts engines
            if [[ -n ${MACOS_QA_ARCHIVE:-} ]]; then need archive; else need "${daemon[@]}"; fi
            ;;
        native-timing)
            : "${MACOS_QA_CHROMIUM_APP:?Set the Brave application path}"
            : "${MACOS_QA_ELECTRON_ZIP:?Set the Electron archive path}"
            need tests "${daemon[@]}" Fixture Shortcuts Timing engines
            ;;
        preview) need tests service-tests sky-cua-overlay-host ExclusionFixture OverlayFixture ;;
        operator)
            need tests service-tests Fixture Operator
            ;;
        operator-soak) need archive Fixture Operator ;;
        preview-regions)
            need tests RegionStage RegionTransfer
            ;;
        appshot-fence)
            : "${MACOS_QA_FENCE_BASE:?Set the archive to compare latency with}"
            need tests service-tests archive Fixture Fence
            ;;
        presence) need "${daemon[@]}" ;;
        launch) need archive Fixture LaunchFixture ;;
        packaging) need archive ;;
        # Builds its own tools below.
        panel-recovery) ;;
        browse)
            : "${MACOS_QA_CHROMIUM_APP:?Set the Chrome for Testing application path}"
            : "${MACOS_QA_BROWSE_EXTENSION:?Set the official unpacked Browse extension path}"
            need archive BrowseToolbar engines
            ;;
        upgrade | upgrade-denied) need archive Fixture ;;
        upgrade-continuity)
            : "${MACOS_QA_ARCHIVE:?Set the signed Build A archive for upgrade-continuity}"
            need archive Fixture
            ;;
        cua | cua-cancellation | cua-denied | cua-screen-only) need archive Fixture ;;
        gestures)
            : "${MACOS_QA_CHROMIUM_APP:?Set the Brave application path}"
            : "${MACOS_QA_ELECTRON_ZIP:?Set the Electron archive path}"
            need archive Fixture Gestures engines
            ;;
        cross-drag) need archive Fixture CrossDrag ;;
        indexed) need archive Fixture Background Indexed ;;
        background_only) need archive Fixture Background ;;
        background_web | background_pointer) need archive Fixture Background engines ;;
        background_editor | background_typing) need archive Fixture Background Shortcuts ;;
        webkit_foreground) need archive Fixture WebKitProbe ;;
        sequence)
            : "${MACOS_QA_ARCHIVE:?Pin the desktop archive for sequence replay}"
            need archive Fixture Keypad ReadingList VirtualDisplay
            ;;
        effects | checked-effects)
            : "${MACOS_QA_ARCHIVE:?Pin the desktop archive for effect replay}"
            need archive Fixture Effects
            ;;
        fast-actions) need archive Fixture Effects Keypad ReadingList ;;
        display-recovery) need archive Fixture DisplayRecovery ;;
        signed-observation) need archive SignedObservation ;;
        exclusion) need archive ExclusionFixture ;;
        *) fail "Unknown macOS QA suite: $suite" 2 ;;
    esac
done

# The stage holds one archive, and shortcuts picks its target by whether it is there.
if needed archive; then
    mixed="These suites test different packages. Set MACOS_QA_ARCHIVE or run them separately."
    for archive in "${archives[@]}"; do
        [[ $archive == "${archives[0]}" ]] || fail "$mixed" 2
    done
    ! selected shortcuts || [[ -n ${MACOS_QA_ARCHIVE:-} ]] || fail "$mixed" 2
fi

# Leftovers from another suite would only make the guest archive larger. Clones
# make restaging free, so everything except the Python runtime starts over.
find "$stage" -mindepth 1 -maxdepth 1 ! -name bin ! -name lib -exec rm -rf {} +
find "$stage/bin" -mindepth 1 ! -name python3.12 -delete

put() { # source, staged path
    mkdir -p "$(dirname "$stage/$2")"
    cp -c "$1" "$stage/$2"
}

# On its own, xcrun can pick a newer Command Line Tools SDK that the selected Xcode
# cannot use. Everything below compiles against the SDK of that Xcode.
SDKROOT=${SDKROOT:-$(xcrun --sdk macosx --show-sdk-path)}
export SDKROOT
toolchain=$(xcrun swiftc --version 2>&1 && xcrun clang --version && xcrun --show-sdk-build-version)

# Compiles "$@" to $cache/$name unless its sources, flags and toolchain are unchanged.
# The stamp goes first and comes back last, so an interrupted build never looks current.
build() {
    local name=$1 out=$cache/$1 arg key
    shift
    key=$(
        printf '%s\n' "$toolchain" "$@"
        for arg; do
            if [[ -f $arg ]]; then shasum -a 256 "$arg"; fi
        done
    )
    if [[ -x $out && -f $out.stamp && $(<"$out.stamp") == "$key" ]]; then return; fi
    echo "Compiling $name" >&2
    rm -f "$out.stamp"
    "$@" -o "$out"
    printf '%s\n' "$key" >"$out.stamp"
}

fixture() {
    local name=$1 source=scripts/macos_qa/$1.swift
    local swift=(xcrun swiftc -target arm64-apple-macosx14.0)
    local objc=(xcrun clang -target arm64-apple-macosx14.0 -fobjc-arc -framework AppKit)
    case $name in
        CompactContext | Fence | Revisions) build "$name" "${swift[@]}" -swift-version 6 "$source" ;;
        RegionStage | RegionTransfer) build "$name" "${swift[@]}" -O "$source" ;;
        Keypad) build "$name" "${swift[@]}" -D KEYPAD scripts/macos_qa/Sequence.swift ;;
        ReadingList) build "$name" "${swift[@]}" scripts/macos_qa/Sequence.swift ;;
        OrderTrace.dylib) build "$name" "${objc[@]}" -dynamiclib scripts/macos_qa/OrderTrace.m ;;
        VirtualDisplay) build "$name" "${objc[@]}" scripts/macos_qa/VirtualDisplay.m ;;
        SignedObservation)
            # Top-level code in a program of several files has to be in main.swift.
            mkdir -p "$cache/signed"
            cp scripts/macos_qa/Fixture.swift "$cache/signed/main.swift"
            build "$name" "${swift[@]}" -D SIGNED_OBSERVATION "$cache/signed/main.swift" \
                scripts/macos_qa/SignedObservation.swift
            ;;
        *) build "$name" "${swift[@]}" "$source" ;;
    esac
}

# No compiler outlives this script, whichever step fails first.
trap wait EXIT
fixtures=()
pids=()
for name in $needs; do
    case $name in
        tests | service-tests | archive | engines | sky-cua-*) continue ;;
    esac
    fixture "$name" &
    fixtures+=("$name")
    pids+=($!)
done

# The guest's Command Line Tools Python is too old for the shared MCP harness.
python=$(realpath "$(uv python find --managed-python 3.12)")
runtime=$(dirname "$python")/../lib/python3.12
key="$python $(stat -f '%m %z' "$python" "$runtime" | tr '\n' ' ')"
if [[ ! -x $stage/bin/python3.12 || ! -f $stage/lib/python3.12/os.py ||
    ! -f $cache/python.stamp || $(<"$cache/python.stamp") != "$key" ]]; then
    rm -f "$cache/python.stamp"
    cp -c "$python" "$stage/bin/python3.12"
    rsync -a --delete --exclude=site-packages --exclude=__pycache__ "$runtime" "$stage/lib/"
    printf '%s\n' "$key" >"$cache/python.stamp"
fi

if needed tests; then
    macos=(sky-cua-macos-core sky-cua-ax sky-cua-macos)
    packages=(--lib)
    for name in "${macos[@]}"; do packages+=(-p "$name"); done
    ! needed service-tests || packages+=(-p sky-cua-service --bin sky-cua-service)
    ! selected operator preview-regions || packages+=(--release)
    cargo nextest list --locked --list-type binaries-only --message-format json "${packages[@]}" |
        "$python" -c '
import json, sys
for binary in json.load(sys.stdin)["rust-binaries"].values():
    print(binary["binary-name"].replace("_", "-"), binary["binary-path"], sep="\t")
' >"$cache/tests.tsv"
    while IFS=$'\t' read -r name path; do
        put "$path" "tests/$name"
    done <"$cache/tests.tsv"
    for name in "${macos[@]}"; do
        [[ -x $stage/tests/$name ]] || fail "Cargo reported no $name tests"
    done
    ! needed service-tests || [[ -x $stage/tests/sky-cua-service ]] ||
        fail "Cargo reported no sky-cua-service tests"
fi

packages=()
for name in "${daemon[@]}"; do
    ! needed "$name" || packages+=(-p "$name")
done
if ((${#packages[@]})); then
    cargo build --locked "${packages[@]}"
    for name in "${daemon[@]}"; do
        needed "$name" || continue
        put "target/debug/$name" "$name"
        # A clone keeps its old time, and the freshness gate in the guest compares that
        # with the sources. A checkout makes those newer without a new link.
        touch "$stage/$name"
    done
fi

failed=
for index in "${!pids[@]}"; do
    if wait "${pids[index]}"; then
        put "$cache/${fixtures[index]}" "${fixtures[index]}"
    else
        failed+=" ${fixtures[index]}"
    fi
done
[[ -z $failed ]] || fail "Could not compile$failed"

# Only the requested, self-contained application runtimes travel to the VM.
if selected operator-soak && [[ -n ${MACOS_QA_SOAK_SECONDS:-} ]]; then
    printf '%s\n' "$MACOS_QA_SOAK_SECONDS" >"$stage/soak-seconds"
fi
if selected appshot-fence; then
    put "$MACOS_QA_FENCE_BASE" fence-base.tar.gz
fi
if selected browse; then
    browse=${MACOS_QA_BROWSE_BINARY:-$(command -v browse || true)}
    if [[ ! -x "$browse" ]] || ! /usr/bin/lipo -verify_arch arm64 "$browse" 2>/dev/null; then
        fail "Set MACOS_QA_BROWSE_BINARY to the standalone arm64 Browse executable. The npm launcher depends on files outside the guest."
    fi
    if [[ -n ${MACOS_QA_PREVIOUS_ARCHIVE:-} ]]; then
        put "$MACOS_QA_PREVIOUS_ARCHIVE" previous.tar.gz
    fi
    if [[ -n ${MACOS_QA_BRAVE_APP:-} ]]; then
        [[ -x "$MACOS_QA_BRAVE_APP/Contents/MacOS/Brave Browser" ]] ||
            fail "MACOS_QA_BRAVE_APP is not Brave: $MACOS_QA_BRAVE_APP"
        COPYFILE_DISABLE=1 tar -cf "$stage/Brave.tar" -C "$(dirname "$MACOS_QA_BRAVE_APP")" "$(basename "$MACOS_QA_BRAVE_APP")"
    fi
    put "$browse" bin/browse
    COPYFILE_DISABLE=1 tar -cf "$stage/Browse.tar" -C "$MACOS_QA_BROWSE_EXTENSION" .
fi
if selected upgrade upgrade-denied; then
    codex=${MACOS_QA_CODEX_BINARY:-$(command -v codex)}
    /usr/bin/lipo -verify_arch arm64 "$codex"
    put "$codex" bin/codex
fi
if selected upgrade-denied || { selected browse && [[ -n ${MACOS_QA_NODE_ONLY:-} ]]; }; then
    put "${MACOS_QA_NODE_ONLY:?Set the #112 component archive}" node-only.tar.gz
fi
if selected upgrade-continuity && [[ -n ${MACOS_QA_UPGRADE_ARCHIVE:-} ]]; then
    put "$MACOS_QA_UPGRADE_ARCHIVE" upgrade-b.tar.gz
fi
if needed archive; then
    archive=${archives[0]}
    if [[ -z $archive ]]; then
        SKY_CUA_MACOS_SIGNING_IDENTITY=- "$python" install.py build
        archive=dist/sky-cua-darwin-arm64.tar.gz
    fi
    put "$archive" sky-cua-darwin-arm64.tar.gz
fi
if needed engines && [[ -n ${MACOS_QA_CHROMIUM_APP:-} ]]; then
    [[ "$MACOS_QA_CHROMIUM_APP" == *.app && -f "$MACOS_QA_CHROMIUM_APP/Contents/Info.plist" ]] ||
        fail "MACOS_QA_CHROMIUM_APP is not an application: $MACOS_QA_CHROMIUM_APP"
    COPYFILE_DISABLE=1 tar -cf "$stage/Chromium.tar" -C "$(dirname "$MACOS_QA_CHROMIUM_APP")" "$(basename "$MACOS_QA_CHROMIUM_APP")"
fi
if needed engines && [[ -n ${MACOS_QA_ELECTRON_ZIP:-} ]]; then
    put "$MACOS_QA_ELECTRON_ZIP" Electron.zip
fi
if selected panel-recovery; then
    panel="$stage/panel-recovery"
    PYTHONPATH=scripts "$python" -B -m macos_qa.panel_recovery build --tools "$panel"
    fixture VirtualDisplay
    put "$cache/VirtualDisplay" panel-recovery/VirtualDisplay
    # A release host accepts the order trace, so an archive is tested as shipped.
    if [[ -n ${MACOS_QA_ARCHIVE:-} ]]; then
        tar -xzf "$MACOS_QA_ARCHIVE" -C "$panel" --strip-components 4 \
            sky-cua-darwin-arm64/bin/runtimes/darwin-arm64/sky-cua-overlay-host
    else
        cargo build --release --locked -p sky-cua-overlay-host
        cp target/release/sky-cua-overlay-host "$panel/"
    fi
fi
