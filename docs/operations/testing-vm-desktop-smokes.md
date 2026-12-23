# Testing VM Desktop Smokes

Use this reference before running the real desktop matrix through `scripts/run_gui_testing_vm_smoke.py`.

## Connection

The libvirt domain is named `testing-vm`, but SSH may not resolve that hostname from the host. The session VM exposes SSH through the user-mode port forward:

```bash
--host 127.0.0.1 --port 22222 --user skycua \
--ssh-option StrictHostKeyChecking=no \
--ssh-option UserKnownHostsFile=/absolute/path/to/known_hosts
```

If a command fails with `Could not resolve hostname testing-vm`, rerun with the port-forward form instead of debugging the smoke itself.

If the domain does not start because a storage file is missing, its files moved. Compare the paths in `virsh -c qemu:///session dumpxml --inactive testing-vm`, and the backing file that `qemu-img info` reports for the disk, with where the files are now.

## Start the VM

Start the libvirt session daemon in its own unit first:

```bash
systemd-run --user --unit=libvirt-session-virtqemud -p Type=notify -p KillMode=process virtqemud
virsh -c qemu:///session start testing-vm
```

Otherwise the first `virsh` call starts the daemon inside the caller's systemd scope, and the VMs run there too. When that agent session ends, systemd stops the scope and kills every VM in it.

`systemd-run` fails if a daemon is already running. `cat /proc/$(pgrep -x virtqemud)/cgroup` shows where. If it is in its own unit, continue with `virsh`. If it is in a session scope, shut down its VMs, wait two minutes without `virsh` calls until the daemon exits, then run the commands again.

## Guest glibc

The runner builds on the host, so the guest needs a glibc at least as new as the host's. The runner compares both versions before it builds or syncs, and stops when the guest is older. Upgrade glibc in the guest, then run again:

```bash
ssh -p 22222 skycua@127.0.0.1 'sudo pacman -Sy --noconfirm glibc'
```

Do not run a full `pacman -Syu` for this. The domain boots a kernel stored on the host, so a full upgrade can replace the guest's modules with ones that do not match it.

## Session Selection

Select the intended desktop inside the guest before every real-session profile:

```bash
ssh -p 22222 skycua@127.0.0.1 'cd /workspace && sudo scripts/testing-vm/select-session.sh hyprland'
ssh -p 22222 skycua@127.0.0.1 'cd /workspace && sudo scripts/testing-vm/select-session.sh cosmic'
ssh -p 22222 skycua@127.0.0.1 'cd /workspace && sudo scripts/testing-vm/select-session.sh plasma'
```

The selector rewrites the greetd/GDM target, kills stale compositor and sky-cua processes for `skycua`, and restarts the display manager. Skipping it can leave stale Wayland sockets or the previous compositor alive, which turns profile failures into misleading environment noise.

Confirm the active session cheaply:

```bash
ssh -p 22222 skycua@127.0.0.1 'pgrep -a "kwin_wayland|Hyprland|cosmic-session|cosmic-comp"; ls -l /run/user/1000/wayland-*'
```

Observed display names:

- Plasma/KWin: `--desktop-env KDE --wayland-display wayland-0`
- Hyprland: `--desktop-env Hyprland --wayland-display wayland-1`
- COSMIC: `--desktop-env COSMIC --wayland-display wayland-1`

## Per-session checks

Choose the active display above and a profile from the [runner](gui-desktop-test-harness.md#runner).
For i3, use `--desktop-env i3`. The guest discovers its Xorg display.

Use `--skip-host-build` only when host release/dev artifacts were already rebuilt after the code under test. Otherwise let the runner rebuild and rsync the current checkout.

## False Trails

- `scripts/live_wayland_pointer_smoke.py --help` is not an inert help path; it can launch the GTK fixture. On hosts without Python `gi`, it fails before proving anything useful.
- The layer-shell overlay profile uses sky-cua's service-backed screenshot request. A stale `WAYLAND_DISPLAY` can still prevent the overlay host from connecting; switch the guest session first when targeting a specific desktop.
- The KWin system-install profile must run from Plasma. If the guest is still COSMIC, it can exit before `host-framebuffer-ready.json` appears and report remote exit 67.
- The ydotool control socket can be a Unix datagram socket. Do not use `UnixStream::connect` as the readiness test; check that the path is a socket or prove it with a real `ydotool key ...` command.

## Browser and desktop coverage

The `codex-cua` profile needs a disposable, paired [Browse profile](../features/opencode-browse.md)
in the guest. The Linux host stages the development plugin and its private
REPL under `target/codex-cua-plugin` before syncing. Prepare the public
[Linux runtime seed](cua-node-dependency-bumps.md) on the host. The guest
uses this bundle without a Git checkout or runtime build. Run without
`--skip-sync` the first time and after changing the bundle.

The smoke opens its own tab and checks the submitted marker, viewport
scroll and canvas token independently. Lending an existing tab is a
separate test in the macOS Browse suite.
