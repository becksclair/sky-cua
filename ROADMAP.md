# sky-cua roadmap

This file is the curated index of active workstreams. For durable behavior,
see [`docs/features/`](docs/features/). For tactical memory, see
[`NOTES.md`](NOTES.md). For active forward-looking design, see
[`plans/`](plans/).

Closed boxes link to the feature doc that describes the shipped behavior.
Open boxes link to the active ExecPlan that owns the work.

## Phase: macOS parity

The macOS backend lands in two steps: an initial desktop lane at Windows-v1
parity, then the follow-ups below, which are deliberately outside the initial
pass and are the first work to pick up once it is proven.

- [x] Initial macOS desktop backend (`sky-cua-macos`: Accessibility tree and
      semantic actions on non-blocking per-application worker lanes,
      ScreenCaptureKit capture, CoreGraphics window and display enumeration,
      CGEvent input, System Settings permission guidance, automatic
      replacement of a stale daemon after a rebuild, and a per-platform
      verification gate) —
      [`docs/features/macos-desktop-backend.md`](docs/features/macos-desktop-backend.md)
  - [x] Live proof through the MCP client on a real macOS session: doctor,
        app and window listing, observe with screenshot, semantic action,
        pointer and keyboard input (2026-11-11, single Retina display)
  - [x] [Live probes and dormant Chromium/Electron trees](docs/research/2026-12-macos-desktop-probes.md)
        including a slow AX responder and obscured-window activation
  - [ ] Live proof on multiple displays with mixed scale factors and of the
        missing-permission guidance
  - [ ] Dialog-aware window model: attribute sheets, popovers, and other
        child windows to their parent (focus from Accessibility instead of
        z-order, child windows included in the parent's capture), and
        surface app-modal and floating panels that live above the normal
        window layer
  - [ ] Report pixel-space element bounds on the `observe` path, and keep a
        deadline-truncated tree's text instead of dropping it
- [x] macOS agent cursor overlay host — the overlay host's generic logic is
      a platform-neutral surface host with a Wayland layer-shell platform and
      a macOS panel platform (`macos_panel`: one click-through, non-shareable
      panel per screen, the shared WGPU renderer on Metal, the main run loop
      for pacing). The panels are deliberately excluded from screen captures,
      so the overlay does not blink for observations and does not appear in
      the user's recordings. `macos_native` reports that the system pointer
      cannot be hidden through public interfaces —
      [`docs/features/agent-cursor-overlay.md`](docs/features/agent-cursor-overlay.md)
  - [x] Live proof on a real macOS session: the overlay appears, lands on
        the action point, passes clicks through, stays out of captures, and
        exits with its service (2026-11-13, single Retina display)
  - [x] Live proof of display sleep and of covered panels: motion holds
        while every panel is covered, gestures are abandoned and the frame
        timer idles after a second, and the cursor glides to its latest
        target when a panel is uncovered; a sleeping display keeps taking
        frames (2026-11-14)
  - [ ] Live proof on multiple displays, a real display hot-plug, the real
        lock screen, other Spaces, and full-screen applications
  - [x] Live-smoke the refactored Wayland layer-shell platform on KDE:
        glide, hide-for-capture, and visible-overlay smokes (2026-11-13)
  - [ ] Live-smoke the refactored layer-shell platform on Hyprland, and run
        the click-through and KWin effect lanes on KDE
- [ ] Pointer-preserving input on macOS (process-targeted event delivery) so
      agent actions do not move the user's real cursor or steal focus —
      findings in [`docs/research/2026-11-macos-per-window-targeting.md`](docs/research/2026-11-macos-per-window-targeting.md)
  - [x] Targeted captures leave the window where it is, and keyboard input
        without a Command or Control chord is posted to an unfocused
        window's process when Accessibility confirms it is the application's
        key window (2026-11-14)
  - [x] Left clicks on an unfocused window: window-addressed mouse events,
        with synthetic activation and a priming click at the window's
        activation point for applications that need them (2026-11-14)
  - [ ] Secondary clicks, drags, scrolling, and pointer moves on an unfocused
        window; scroll events addressed to a window had no effect when probed
  - [x] [Daemon clicks in Brave and Electron](docs/research/2026-12-macos-desktop-probes.md)
        on content, Brave Back and Electron Close. Both element presses
        and coordinate clicks kept the cover and sibling above the target.
  - [ ] Menu shortcuts (Command and Control chords) to an unfocused window
  - [x] Agent cursor overlay ordered directly above the target window, so
        windows in front of the target also cover the cursor (2026-11-15)
- [ ] macOS session presence (idle display and system sleep assertions) —
      sketched in [`docs/features/session-presence.md`](docs/features/session-presence.md)
- [ ] Application launch on macOS (`desktop_launch_app`)
- [ ] Browser-use on macOS: native-messaging host manifests under
      `~/Library/Application Support/<browser>/NativeMessagingHosts` and the
      extension-host payload for `darwin`
- [ ] macOS installer, standalone release, and `cua_node` target (the build
      and install scripts hardcode `linux-x64-glibc` and classify a Mac as
      `linux-arm64`; the `bin/` wrappers only work from a checkout through
      their `target/release` fallback)
- [ ] CUA action surface (`execute_cua_action`) and the `@heliasar/sky-cua`
      Darwin facade, which currently throws `SKY_CUA_TARGET_UNAVAILABLE`
- [ ] Appshots on macOS (`get_app_state_for_window`; the capability is
      Linux-gated today)
- [ ] A sky-cua-owned permission identity (signed application bundle with a
      stable identity) so Accessibility and Screen Recording grants belong to
      sky-cua instead of the host application that launched it
- [ ] Hosted macOS CI job running the macOS verification gate

## Phase: Linux desktop parity

- [x] Isolated xpra desktop (private X11 desktop the computer-use agent owns;
      `[isolated_desktop]` config, `desktop_launch_app`, read-only viewer) —
      [`docs/features/isolated-xpra-desktop.md`](docs/features/isolated-xpra-desktop.md)
  - [x] Live host-leak and headline `desktop_launch_app` end-to-end run plus the
        `isolated-xpra` VM smoke profile (proven 2026-07-07: VM profile green
        on COSMIC guest, live host-leak + MCP end-to-end re-proven on KDE
        host)
  - [x] Private AT-SPI lifecycle (isolated launcher/registry bootstrap,
        activation fallback, exact-owner persistence/reuse, and teardown;
        live host proof 2026-08-12; full Arch testing-vm rerun pending)
- [x] AT-SPI rich readback — [`docs/features/atspi-rich-readback.md`](docs/features/atspi-rich-readback.md)
- [x] Detached session-env repair — [`docs/features/session-env-repair.md`](docs/features/session-env-repair.md)
  - [x] Add stripped-env repair to the curated VM runner profile set
        (`session-env` profile, curated member)
  - [x] Non-Codex host smoke (OpenCode/Pi) once VM lane is live
- [x] Session presence (Linux unlock plus lock/suspend inhibition, MCP tools,
      and CLI surface) — [`docs/features/session-presence.md`](docs/features/session-presence.md)
  - [x] Windows power-request inhibition backend (verified live on the
        devbox VM; display inhibition untestable over SSH)
- [x] KWin and X11 workspace metadata — [`docs/features/kwin-x11-workspace-metadata.md`](docs/features/kwin-x11-workspace-metadata.md)
  - [ ] Capture a dedicated `list_resources(surface="desktop", resource="windows")` workspace artifact on real KWin and X11
- [x] KWin window targeting (focused_window + verified activation via KWin scripting) — [`docs/features/kwin-window-targeting.md`](docs/features/kwin-window-targeting.md)
- [x] Linux virtual input (`LinuxVirtualInput` backend) — [`docs/features/linux-virtual-input.md`](docs/features/linux-virtual-input.md)
  - [x] Privileged helper fast path for Wayland input (root `sky-cua-input-helper` service) — [`docs/features/linux-virtual-input.md`](docs/features/linux-virtual-input.md)
- [x] Native agent cursor overlay — [`docs/features/agent-cursor-overlay.md`](docs/features/agent-cursor-overlay.md)
  - [x] WGPU-only Wayland layer-shell visible renderer with evented pointer tracking; legacy SHM, GNOME actor, and X11 shaped-window renderers retired to honest unsupported/Noop reporting
  - [x] Phone-parity cursor motion: Mover2D vehicle steering, eased heading rotation, arrival-gated gesture feedback, spec-driven trail resample, and cloud bloom on the desktop WGPU host, pinned by cross-language mover fixtures, an offline dense-frame dump, and the live motion harness (`scripts/overlay_motion_animations.py`); portal-MP4 recording and the VM overlay profiles remain as verification gaps tracked in the feature doc
  - [ ] Follow-on X11 WGPU visible overlay host
  - [ ] Follow-on no-no input interception and optional sound feedback
- [x] Compositor cursor hiding (KWin / Hyprland / COSMIC adapters; X11/GNOME values retained only for compatibility) — [`docs/features/compositor-cursor-hiding.md`](docs/features/compositor-cursor-hiding.md)
  - [x] Local KWin cursor shim deploy/update tooling (`install_kwin_effect.py`, `--kwin-effect` deploy flags, rotating generated ids, BuildId convergence — tooling never restarts KWin)
  - [x] Unpatched COSMIC transparent-Xcursor mode (VM-only fallback)
  - [ ] Long-term unpatched COSMIC path or accepted upstream integration
- [x] Wayland fallback vision anchor — one honest native-window anchor with no
      invented semantics, live-proven through the mpv agent-loop fixture —
      [`docs/features/wayland-fallback-vision-anchor.md`](docs/features/wayland-fallback-vision-anchor.md)
- [x] Service desktop request lane — cached nonblocking health capabilities,
      single background refresh/repair, serialized desktop work, bounded
      read-only deadlines, and watchdog-owned cursor cleanup —
      [`docs/features/service-desktop-request-lane.md`](docs/features/service-desktop-request-lane.md)
- [x] Linux portal and EIS resilience — session cleanup, worker/device recovery,
      XKB modifier fidelity, and compositor-cache repair —
      [`docs/features/linux-portal-resilience.md`](docs/features/linux-portal-resilience.md)
- [x] CDUL-inspired Linux enhancements (terminal `command_line` fidelity,
      granular input doctor diagnostics, AT-SPI app-root prefiltering,
      GNOME setup-message polish) —
      [`docs/features/linux-targeting-and-diagnostics.md`](docs/features/linux-targeting-and-diagnostics.md)
- [x] Linux session accessibility — `IsEnabled` assertion, unregistered-app
      diagnostics, dormant Chromium/Electron tree activation, and the
      installer's `environment.d` `ACCESSIBILITY_ENABLED=1` drop-in —
      [`docs/features/linux-targeting-and-diagnostics.md`](docs/features/linux-targeting-and-diagnostics.md)

## Phase: Windows parity

- [x] Windows UIA inspection and semantic actions — [`docs/features/windows-uia-automation.md`](docs/features/windows-uia-automation.md)
  - First-class `focus_element`, `activate_element`, `select_element`,
    `expand_element`, `collapse_element`, `toggle_element` against UIA patterns
- [ ] Windows capture ladder (WGC / DXGI before GDI) — [`plans/windows_capture_ladder.md`](plans/windows_capture_ladder.md)
- [ ] Windows agent cursor overlay and host IPC
  - [x] Refactor overlay host platform modules so Linux-only cursor and
        compositor code is cfg-scoped outside shared imports and contracts
  - [x] Split service overlay transport boundaries by platform: Unix domain
        socket client on Unix, localhost TCP (`serve --tcp`) selected as the
        non-Unix transport for `sky-cua-overlay-host.exe`; Windows-target
        service compilation proves the boundary
  - [ ] Add a Windows visible overlay host using a transparent, click-through,
        topmost layered window that renders the agent cursor without stealing
        focus
  - [ ] Prove Windows overlay behavior with target checks and a Windows VM:
        topmost visibility, click-through behavior, cursor position updates,
        DPI/multi-monitor handling, and cleanup on host exit
  - [ ] Consider global native cursor hiding only as an explicitly risky,
        opt-in backend after visible overlay support is live; avoid making
        brittle process-local `ShowCursor(FALSE)` behavior the default design
- [ ] Broader Windows app-shell live smokes (Edge, Sumwall, others) — [`plans/windows_app_shell_smokes.md`](plans/windows_app_shell_smokes.md)
- [x] Native Windows/UIA readback (`text`, `numeric_value`, `supports_editable_text`) — live-proven 2026-07-07 against Notepad (editable text) and a Mouse Properties pointer-speed slider (RangeValue) — [`docs/features/windows-uia-automation.md`](docs/features/windows-uia-automation.md)

## Phase: Host portability

- [x] Complete CUA stack ownership — one fixed-root native + persistent Node
      standalone artifact, Codex/OpenClaw consumer projections, canonical model
      documentation, and persistent Phone JS —
      [`docs/features/complete-cua-stack-ownership.md`](docs/features/complete-cua-stack-ownership.md)
  - [x] Linux x86-64 glibc producer emits one complete standalone archive and
        installs at one fixed XDG data root
  - [x] Codex Desktop IAB/Brave proof after the consumer package restart
  - [x] Prove truthful dual-transport Browser behavior:
        Codex task IAB must be `host_provided_iab`, Chrome-family control must
        remain `extension_native_host`, and a relabeled extension must fail IAB
        acceptance before tab creation — fresh Codex task
        `019f8499-1bcd-7f13-8966-a392574a81d5` proved the IAB
        screenshot path without selector environment variables
  - [x] Persistent Phone JS screenshot/action/lifecycle acceptance on an
        Android 36 emulator target
  - [x] Pinned Acorn and Acorn Walk `node_repl` loaders for generated/minified
        JavaScript inspection, with offline package-tree and installed-runtime
        acceptance
  - [x] Hermes Agent deploy target with transactional two-server config
        projection and real model-turn MCP acceptance —
        [`docs/features/hermes-agent-integration.md`](docs/features/hermes-agent-integration.md)
- [x] Codex Desktop compatibility (one active `computer-use` server, Browser Use companion, native-host preflight) — [`docs/features/codex-desktop-compat.md`](docs/features/codex-desktop-compat.md)
- [x] Fixed-root ChatGPT/Claude/OpenCode installation and skill convergence,
      including native plugin cache refresh, legacy router migration, and live
      AppShot-bound desktop/Nightly actions —
      [`complete CUA stack ownership`](docs/features/complete-cua-stack-ownership.md)
- [x] Installer follow-ups: shared Claude config locking, Browser-disabled and
      absent-package handling, self-contained development fallback, native API
      compatibility checks, and extracted host projection modules —
      [`Codex compatibility`](docs/features/codex-desktop-compat.md),
      [`Claude host support`](docs/features/claude-code-host.md)
  - [x] Consistent Chrome off/on reconciliation and source-less disabled
        preflight preservation of marketplace/feature configuration
  - [x] Keep native Browser baseline app-owned; activate the fixed-root
        navigation helper through a focused supplemental Codex skill
- [x] OpenCode/Pi MCP host smoke parity
- [x] Claude Code host support (plugin manifest + marketplace, `--host claude-code` installer, `~/.claude/skills` sync, `~/.claude/settings.json` deny-built-in-computer-use + auto-approve sky-cua) — [`docs/features/claude-code-host.md`](docs/features/claude-code-host.md)
- [x] Canonical MCP tool surface — [`docs/features/mcp-tool-surface.md`](docs/features/mcp-tool-surface.md)
  - [x] Installed MCP probe, Android emulator phone smoke, and OpenCode VM
        host smoke passed on the canonical surface
  - [ ] Broader cross-desktop VM matrix remains a release gate for
        display-specific runtime changes
- [ ] Configurable agent surfaces (independent desktop/browser/phone MCP projection + provisioning-time skill projection) — [`plans/configurable_agent_surfaces.md`](plans/configurable_agent_surfaces.md)
- [x] Agent-agnostic screenshot delivery (browser MCP image blocks + persisted capture paths, `observe(surface="desktop", screenshot_delivery="inline")`, one CSS-pixel browser coordinate space) — [`docs/features/browser-mcp-tools.md`](docs/features/browser-mcp-tools.md)
  - [x] Per-model fail-closed image delivery with bounded model-facing semantic
        projections for text-only desktop, browser, and phone observes; locally
        proven through Pi and Codex CLI, including a physical CompanionDirect phone
  - [ ] Re-run the VM smoke matrix for the CSS-pixel browser contract (only the live KDE host is verified so far)
- [x] Display-targeted desktop screenshots (single-screen capture: main-display default, explicit display/window selectors, and snapshot coordinate remapping) — [`docs/features/display-targeted-screenshots.md`](docs/features/display-targeted-screenshots.md)
- [x] Native Linux AppShot producer (dedicated service/Node API, proven window crop, app identity, AT-SPI text, private TTL artifacts) — [`docs/features/native-linux-appshots.md`](docs/features/native-linux-appshots.md)
  - [x] Desktop observation visual attachment now prefers focused/selected window crops, falls back only to target/primary display scopes, and exposes `inspection_image_path` for visual inspection
- [ ] Future project, after AppShots: consumer registration and action broker.
      Persistent Sky CUA owns native keybindings/input, permissions,
      capture/action execution, routing, and lifecycle. Clients such as Codex
      Desktop, OpenCode, and OpenClaw register their identity and subscribed
      actions, then receive scoped, authenticated events and artifacts over
      IPC.
- [x] First-class browser MCP tools for `user_chrome` — [`docs/features/browser-mcp-tools.md`](docs/features/browser-mcp-tools.md)
  - [x] Explicit host opt-in gate for OpenCode/Pi, with Codex Desktop kept on the companion Browser Use path
  - [x] Real user-tab listing, session-owned tab creation, existing-tab claiming, and Brave/Chrome/Chromium socket selection
  - [x] Page snapshots, screenshots, cursor movement, click, text entry, key dispatch, scroll, and navigation against session-owned or claimed tabs
   - [x] Live Brave MCP smoke and installed OpenCode MCP probe for the full browser tool set
   - [x] Heavy-SPA resilience: bounded navigation readiness, retryable deadline-aware AppShots, forwarded observe filters, and tab totals
- [x] Unified daemon-owned browser bridge control plane —
      [`docs/features/unified-browser-bridge-control-plane.md`](docs/features/unified-browser-bridge-control-plane.md)
  - [x] Source implementation: protocol-v1 identity model, daemon scheduler and
        fenced group leases, persistent bridge actors, canonical native-host
        role, raw Codex UDS, normalized direct MCP/OpenClaw/OpenCode/Pi
        provenance, persistent authority-free recovery journal, explicit
        `legacy|hybrid|strict` modes, and bounded browser-status introspection
  - [x] Persist bounded recovery hints atomically and restore only suspended,
        freshly fenced groups; unresolved mutations become
        `recovery_required`, with no authority or operation replay
  - [x] Defer a dedicated typed control UDS until a real non-MCP adapter
        demonstrates demand; keep the frozen v1 frame model and current
        production callers on ordinary service IPC/MCP
  - [x] Installed Codex control-plane proof: navigate, click, type, scroll,
        screenshots, and two simultaneous Codex connections
  - [x] Real Brave overlap: exact installed Codex plus direct MCP, OpenClaw,
        OpenCode, and Pi on independently owned tabs; native-host replacement
        recovered without daemon/socket replacement
  - [x] Focused VM profiles: Codex Desktop, OpenCode MCP, and Pi MCP
  - [ ] Refresh the VM Codex credential and rerun `codex-cua`; the 2026-07-19
        run stopped before tools because its refresh token was revoked
  - [ ] Repair the unrelated Wayland-pointer scroll acknowledgement so the
        aggregate VM `all` profile can reach its browser members
  - [ ] Collect optional large-screenshot tail-latency/RSS evidence before
        changing actor width or transport framing
- [x] Native Linux ChatGPT compatibility ownership —
      [`docs/features/codex-desktop-compat.md`](docs/features/codex-desktop-compat.md)
  - [x] Keep Sky's fixed-root `computer-use` projection and external Browser
        native-pipe client; layer a strict `tab.sky.expectNavigation` helper on
        the native app's complete maintained Browser client/service through its
        public decorator hook, with isolated native connection/navigation proof
  - [x] Disable the retired `browser-use@openai-bundled` identity during
        companion reconciliation
  - [x] Keep the native Browser version app-owned; deploy the helper and
        supplemental activation skill outside the reserved plugin cache,
        with live Nightly navigation and no-op rejection proof after an actual
        ChatGPT restart, without reinstalling or repairing the deployment
  - [ ] Verify a fresh chat's selected skill/client through a model turn
  - [x] Register Brave Nightly's native host, report missing registration per
        detected browser directory, and refresh the smoke extension to
        `1.26.1102.11740`; live-prove its required attach policy, navigation,
        fenced click and nonce readback in the original Nightly process —
        [`docs/features/browser-mcp-tools.md`](docs/features/browser-mcp-tools.md)
- [x] Remove the status-only `managed` browser target from contracts, tool
      rejection paths, status reporting, and docs (managed/isolated browser
      lifecycle was retired 2026-06-11: driving the user's real logged-in
      browser is the product; an isolated profile defeats that purpose) —
      [`docs/features/browser-mcp-tools.md`](docs/features/browser-mcp-tools.md)
- [x] Standalone installer (`python3 install.py install`): replace the fixed
      `${XDG_DATA_HOME:-~/.local/share}/sky-cua` root, then project launchers,
      native-host manifests, skills, detected Codex/OpenClaw integration, and
      no-prompt OpenClaw and Hermes policy -
      [`docs/features/one-shot-installer.md`](docs/features/one-shot-installer.md)
- [x] Standalone release (`python3 install.py build`): durable reusable build
      outputs plus one self-contained
      `dist/sky-cua-linux-x64-glibc.tar.gz`, containing only the latest bundled
      Chrome extension and no generation/rollback/hash-selection contract -
      [`docs/features/release-package.md`](docs/features/release-package.md)
  - [x] Guarded `python3 install.py release` version bump, scoped commit,
        annotated tag, and atomic push.
  - [ ] Restore release publication and Saga deployment. Both ran as Gitea
        workflows and were removed with Gitea on 2026-11-08.
- [ ] Deduplicate the Codex compat-enablement sequence (`install_bundle` ->
      `run_browser_preflight` ->
      `update_codex_config(compat_enablement=compat_plugin_targets_payload(...))`),
      currently duplicated across `install_plugin.py` and
      `deploy_plugin.py:fast_deploy`. This
      is the load-bearing compat-enablement (security) toggle; two copies
      risk a future contract change silently diverging. Extract
      `install_plugin.install_codex_payload(bundle_root, codex_home, *,
      symlink=False, stop_processes=True)` and have the deploy path call it - as a
      deliberate, separately-reviewed change, not a mechanical extract: the
      sites differ (install_plugin skips the process-stop while deploy_plugin
      appends an installed-MCP refresh), so the helper's
      process-stop and error-scope parameterization must preserve each caller's
      behavior.
- [ ] Extend the standalone builder beyond Linux x86-64 glibc by feeding native
      per-platform runtime artifacts into the same flat payload contract; do
      not reintroduce generation stores or platform-specific public installers.
  - [ ] Deferred with the arm64 release lane: add a pinned, checksum-verified
        arm64 Node/QEMU `classic-level` database round-trip. This is not part of
        current x64 Chrome connector acceptance.
- [ ] Detached launch breadth across more desktop/session launchers

## Phase: Android phone control (phone-use)

Active ExecPlan: [`plans/phone-use.md`](plans/phone-use.md). Adds a `phone_*`
tool family and `skills/phone-use` to the existing `sky-cua-client mcp`
process for controlling a real Android phone over USB/wireless ADB, with an
optional companion app (native overlay, accessibility tree, gestures,
notifications) and optional scrcpy acceleration.

- [x] Phase 0 build/host survey — [`docs/research/2026-06-phone-use-android-build-survey.md`](docs/research/2026-06-phone-use-android-build-survey.md)
- [x] Phase 1 contract spine: platform model, service routing, config/env,
      MCP tool family, fakes (source landed, green)
- [x] Phase 2 ADB baseline + wireless control (source landed; live device
      proof pending)
- [x] Phase 3 snapshots, coordinate mapping, cursor planes (source landed)
- [x] Phase 4 Android companion backend host + RPC contract (Rust host and
      `docs/runtime/phone-companion-protocol.md` landed). Live proof achieved on
      the API-36 emulator 2026-06-20: `phone_connection(operation="connect")`
      auto-installs the companion,
      enables its accessibility + notification-listener services, brings up the
      RPC server, and serves `observe(surface="phone")`/accessibility-tree/screenshot through
      `backend=companion`. Three live-only bugs were fixed to get there: the
      expected signing cert is now loaded from the bundled metadata sidecar (it
      was never read, so the signature gate refused every companion); an
      unreadable installed cert proceeds (reported `signature_matches_expected=
      false`) instead of refusing (modern Android hides the cert SHA-256); and the
      RPC token is delivered as an `am start` intent extra instead of a pushed
      file (per-app storage namespaces made the file unreadable by the app, so the
      RPC server never started). Companion bumped to versionCode 2 so installs
      auto-update
- [x] Phase 4b phone-native agent overlay (source landed): the companion draws
      the agent cursor and a persistent "agent in control" edge glow on the
      device via a single full-screen pass-through `TYPE_ACCESSIBILITY_OVERLAY`,
      animated per action (`overlay_active`/`overlay_gesture` RPCs) and hidden
      around model-facing captures. The host-desktop phone-cursor draw
      (`host_cursor_state`/`HostCursorDraw`) was removed. Live proof on the
      API-36 emulator 2026-06-20: the cursor + edge glow render on-device in a
      companion-backed `observe(surface="phone")` capture
- [x] Phase 5 scrcpy acceleration + host-visible overlay (source landed; live
      proof pending). Mid-session crash detection (2s watchdog downgrades the
      capability and hides the host overlay), remap-on-window-resize, and
      explicit-serial window adoption are implemented in source; live-smoke
      proof of these scrcpy paths remains pending.
- [x] Phase 6 packaging, `skills/phone-use`, docs, installed MCP proof
      (skill, docs, bundling, canonical installed `tools/list` proof, and the
      installed ADB-baseline phone smoke landed — [`docs/features/phone-use.md`](docs/features/phone-use.md)).
      Install-bearing bootstrap now
      auto-enables the companion's accessibility + notification-listener services
      over ADB (read-merge-write of `enabled_accessibility_services` + global
      flag; `cmd notification allow_listener` for the listener), verifies via the
      health probe, and surfaces an actionable `PhoneCompanion*ManualSetup`
      diagnostic (and opens the on-device Accessibility screen) when an OEM gates
      the grant. Proven end-to-end on the API-36 emulator (both services bind,
      existing services preserved)
- [x] Observation-only native SMS ingress (source, installed companion/runtime,
      `READ_SMS`, named-profile provider query, and replay/checkpoint acceptance
      proven live) — [`docs/features/sms-observation.md`](docs/features/sms-observation.md)
- [ ] Phase 7 adversarial testing
- [ ] Phase 8 full live-smoke and release proof (Redmi/API-36 tablet lane
      blocked until that device is connected). Agent-driven companion-setup
      live-smoke landed — `scripts/live_phone_companion_setup_smoke.py` validates
      the cold-device → reachable-companion workflow (agent or direct driver) by
      adb ground truth plus a pure MCP probe with auto-install off; green on the
      API-36 emulator 2026-06-20. Agent-driven workflow live-smoke landed —
      `scripts/live_phone_workflow_smoke.py` crystallizes the Settings →
      Accessibility navigation and Chrome web-search workflows, each proven by the
      adb resumed-activity ground truth plus a pointer-overlay MCP probe; green on
      the API-36 emulator 2026-06-20 (`--workflow full --agent claude`:
      both workflows reached their target screen, the browser agent surfaced the
      expected answer, and the overlay routed `backend=companion`). The `phone_*`
      tool-driver smoke (`live_phone_use_smoke.py`) full installed run remains
      pending.

## Phase: Performance and runtime tuning

- [x] Model screenshot size and format tuning — [`docs/features/image-size-performance.md`](docs/features/image-size-performance.md)
- [x] Deep performance review backlog closed (criticals through lows fixed or
      explicitly skipped with validation notes) — tracked in `TODO_PERFORMANCE.md`
      (retired; closed by commit `ab63385`)

## Phase: Diagnostics and operator UX

- [x] Curated VM runner profile set — [`docs/operations/gui-desktop-test-harness.md`](docs/operations/gui-desktop-test-harness.md)
  - [x] Profile descriptors with curated membership, registry-driven
        host-framebuffer-proof dispatch, and a `--list-profiles` registry view
  - [x] Final trimmed pre-merge set decided and wired as `--profile curated`:
        `codex-desktop`, `wayland-pointer`, `session-env`, `text-readback`
        (session-agnostic; first full pass on COSMIC 2026-06-12). The cursor
        pixel matrix is inherently per-compositor and stays in the full
        per-session matrix rather than the one-session trimmed gate.
- [x] Consolidated agent test matrix and tool-use performance judge — [`docs/features/codex-cua-tool-use-gate.md`](docs/features/codex-cua-tool-use-gate.md)
  - [x] opencode/pi collapsed from four dialog-dismiss runs to one read-only
        wiring check each on their centralized model profiles
  - [x] Single-run `codex-cua` profile exercises the full computer-use +
        browser-use surface (live Chrome + extension + native host) with a
        deterministic coverage/no-error gate; retired the standalone WebP smoke
  - [x] Host-side `performance_judge` model profile scores tool-use 0-100, hard-fails below a
        threshold, and always emits a triage list for follow-up
- [ ] Doctor/setup wording improvements as new launch environments expose blockers

## Code quality / Ultra-review backlog

Residual findings from the latest ultra-review pass. These are behavior-preserving
structural cleanups, performance fixes, and test gaps, not user-facing features;
pick them off between feature work.

- [ ] Split or reduce god files past the ~800–1000 line threshold:
  - [x] `crates/sky-cua-linux/src/backend.rs` → split into
        `backend/{mod,desktop_backend,action_runtime,elements,tests}.rs` (2026-07-08)
  - [x] `crates/sky-cua-service/src/daemon.rs` → split into
        `daemon/{mod,desktop,phone,browser,session_presence,capture_reuse,agent_cursor,tests}.rs` (2026-07-08)
  - [x] `crates/sky-cua-client/src/mcp_tools/definitions.rs` → split by tool family (advisor plan 009)
  - `crates/sky-cua-linux/src/capture_plan.rs`
  - `crates/sky-cua-client/src/mcp_tools.rs`
  - `crates/sky-cua-windows/src/backend.rs`
  - `crates/sky-cua-linux/src/virtual_input.rs`
  - `crates/sky-cua-chrome-host/src/host.rs`
- [ ] Extract KDE clipboard fallback from the generic action executor and
      introduce a backend-abstracted text-input strategy
- [ ] Centralize `input_backend` dispatch and coordinate-mapping helpers
      (currently scattered across `actions/targeting.rs`, `coords.rs`, etc.)
- [ ] Refactor per-backend input sequences in `actions/mod.rs`
      (`type_text`, `set_value_with_fallback_policy`) into backend strategy
      objects with a single transaction/rollback point
- [ ] Refactor `capture_plan::plan_capture` to replace its 9 positional arguments
      with a config struct and make `CaptureInfo` fallback transitions immutable
- [ ] Reduce repeated discovery on action hot paths:
  - `semantic_scroll_vertical_at` snapshots the full AT-SPI tree for every
    candidate app (N+1)
  - `matched_x11_window_for_request` re-runs X11 window discovery on every
    action request
  - `linux_fallback_snapshot` re-discovers X11 windows after desktop observation
    already fetched them
- [ ] Replace the 10 ms busy-poll in `command_output_with_timeout` with
      exponential backoff or `tokio::process::Command` + `tokio::time::timeout`
- [ ] Deduplicate agent stdout JSON parsing in `live_agent_mcp_smoke.py` and
      consolidate failure-status / tool-identity predicates with
      `_agent_mcp_smoke.py`
- [ ] Reduce `scripts/install_mcp_server.py` god file by extracting helpers
      (preserving install semantics and error handling)
- [ ] Split the agent-smoke cases in `scripts/test_live_smoke_helpers.py` into
      focused test files
- [ ] Add targeted unit tests for high-risk branches:
  - targeted-screenshot retry loop in `backend.rs::capture_screen`
  - XTest and `LinuxVirtualInput` scroll-with-target paths
  - `crop_capture` / `prepare_model_capture_from_image`
  - `reject_unactionable_targeted_capture` short-circuits and non-geometry errors
  - `require_screenshot_image` OK / generic-error branches
  - browser bridge `type_text` and `claim_tab`
  - Windows `windows_doctor_report`
- [ ] Finish or drop the intended `displays/providers.rs` / `displays/tests.rs`
       split if display topology code keeps growing
- [ ] Documented follow-up (UR-101): `crates/sky-cua-service/src/phone/direct/mod.rs:936` `0.0.0.0/::` allowed for WiFi+tether — public `203.0.113.5`/`2001:db8::1` still `InvalidInput`, `wss://` is the public escape, `ufw allow <port>/tcp on wlan0/rndis0` in `docs/runtime/direct-lan.md:40`; keep as `follow_up`, do not revert without product decision
- [x] Direct-LAN cutover (2026-08-25): `SKY_CUA_PHONE_COMPANION_RPC_*` env keys removed from `platform/config.rs:50`/`378`/`all_env_keys` and `.mcp.json:54` forwarding — **breaking change**, operators must use `SKY_CUA_PHONE_DIRECT_*` (`ws://` private LAN/tether `192.168/16`/`10/8`/`fd00::/7` or `wss://` tailnet); `phone/companion/` RPC transport (`client.rs`/`identity.rs`/`SetupActivity`/`RpcServer`/`adb forward` + token) deleted, `phone/protocol.rs` is the sole wire-type source (1508 `nextest` + `test_env_key_contract` 7 green)
- [x] 2026-11-03 deep audit: all 17 hardening plans landed on `main` and were
      retired; the open backlog, rejected findings and execution follow-ups are
      in [the audit backlog](docs/research/2026-11-improve-audit-backlog.md)
  - [ ] EIS fallback can still double-press a chord after a post-injection
        error (`crates/sky-cua-linux/src/portal/eis_fallback.rs:602`)
  - [ ] Close Dependabot PR #22 (zbus 6); rebuild the `opencode/bin`
        cosmic-helper binaries on the MIT `cosmic-protocols` rev

## Backlog / Ideas

- [x] [Optional browser ranking](docs/features/browser-ranking.md) (2026-11-05):
  native Rust MCP path with explicit deterministic matching, Jev at 0.8, and
  Terra fallback; default off. Reusable provider-neutral JSON model client.
  Browser/desktop feasibility evidence informing this boundary follows.
  [`Measured results`](docs/research/2026-11-jev-ui-experiment-results.md) found
  confident stale-banner false success, insufficient gated semantic-target coverage,
  and no demonstrated workflow benefit. [Follow-up](docs/research/2026-11-jev-ranking-thresholds-and-image-fix.md)
  found limited gains at a 0.7 ranking threshold and fixed the image-size rejection.
  A [live browser pilot](docs/research/2026-11-jev-live-browser-pilot.md) then selected
  12/12 additional semantic targets correctly, with zero wrong clicks and 82.4%
  less semantic-case wall time. This is controlled Chrome fixture evidence, not
  native/phone or installed-runtime acceptance. Preserve deterministic gates and
  the full judge.
  The [native desktop pilot](docs/research/2026-11-jev-desktop-ranking-pilot.md)
  subsequently proved 40 correct trials through installed sky-cua against Terra:
  semantic ranking saved 24.3% overall, but with variable latency; image assistance
  saved 11.7% and added no accepted targets. Keep native ranking experimental;
  defer image-assisted integration.
  A [warm semantic repeat](docs/research/2026-11-jev-desktop-warm-repeat.md) saved
  15.7% overall with zero wrong actions, missing the 20% gate and reinforcing the
  experimental disposition.
  The [initial real-workflow attempt](docs/research/2026-11-jev-real-workflow-pilot.md)
  stopped before model calls on KWrite snapshot/focus checks; the corrected
  follow-up below establishes the actual consumer result.
  The [completed edit/save pilot](docs/research/2026-11-jev-real-edit-save-results.md)
  corrected stale snapshot ordering and completed all six workflows, but Jev
  abstained every time: zero Terra calls avoided and 9.0% slower observed total.
  Keep this real workflow on its existing deterministic/Terra path.
  A [real TodoMVC browser workflow](docs/research/2026-11-jev-real-browser-workflow.md)
  at 0.8 then passed three warm paired comparisons against Terra: 26.7% less
  total time, Terra calls 9→3, all six workflows correct. Three wrong low-confidence
  checkbox proposals were rejected and handled by Terra; retain the gated route.
  [Shared page text](docs/research/2026-11-jev-shared-page-text.md) then sent
  page text once per request (89–95% smaller payloads on long pages) with
  unchanged gated accuracy and a replicated 25.2% workflow saving; 0.8 stays.
  [`Original research and experiment design`](docs/research/2026-11-jev-ui-classification-and-testing.md).
- Compositor cursor hiding upstream integrations (Hyprland plugin, COSMIC accepted patch)
- Stronger Windows capture lane: WGC vs DXGI Desktop Duplication tradeoff once one is live
- KWin EIS support for broader pointer/scroll parity; GNOME RemoteDesktop EIS
  pointer and keyboard input is proved in the VM matrix
- Decide whether the X11-targeted keyboard override should also cover XWayland pointer actions
