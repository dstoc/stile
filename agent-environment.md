# Agent Environment

## River (`0.5.2 -xwayland`)

- **Binary:** `/opt/tools/river-out/bin/river`
- **Runtime libraries:** `/opt/tools/river-out/lib/x86_64-linux-gnu`
- **Source & protocol XMLs:** `/opt/tools/river-0.5.2` (`/opt/tools/river-0.5.2/protocol`)

### Running headless

This environment has no `/dev/dri` or active display server. Set:

- `LD_LIBRARY_PATH=/opt/tools/river-out/lib/x86_64-linux-gnu`
- `XKB_CONFIG_ROOT=/usr/share/X11/xkb` (bundled `libxkbcommon` defaults to `/out/share/X11/xkb`)
- `XDG_RUNTIME_DIR` pointing to a `0700` directory
- `WLR_BACKENDS=headless`
- `WLR_RENDERER=pixman`

Example:

```sh
RT=$(mktemp -d) && chmod 700 "$RT"
XDG_RUNTIME_DIR="$RT" \
XKB_CONFIG_ROOT=/usr/share/X11/xkb \
WLR_BACKENDS=headless \
WLR_RENDERER=pixman \
LD_LIBRARY_PATH=/opt/tools/river-out/lib/x86_64-linux-gnu \
/opt/tools/river-out/bin/river -log-level info -c '<command>'
```

## Rust toolchain

- `rustc 1.98.1`, `cargo 1.98.1`, `rustfmt`, `clippy-driver` live in `/home/user/.cargo/bin` (not on default non-login `PATH`). Prepend `/home/user/.cargo/bin` before `/opt/tools/bin` on `PATH` when `rust-toolchain.toml` is present.

## Local checks

Run `scripts/all-checks.sh` from a checkout with Git, Python 3, the pinned Rust toolchain, libxkbcommon development files, River and wtype installed. CI uses Arch's packaged River and links it at the test harness path above.

## Input integration tests

The headless River tests use the `wtype` executable for a virtual keyboard and the wlroots virtual-pointer protocol for pointer gestures. Run them with `cargo test --test river_integration`.

The device-override test uses River's libinput backend and runs separately. In a disposable Linux VM with udev, an active seat accessible to the test user, and write access to `/dev/uinput`, create the test keyboard and the seat's only touchpad:

```sh
cc tests/fixtures/input-device.c -o /tmp/stile-test-device
/tmp/stile-test-device keyboard &
keyboard=$!
/tmp/stile-test-device clickpad &
pad=$!
trap 'kill "$pad" "$keyboard" 2>/dev/null || true' EXIT
udevadm settle
cargo test --test river_integration device_overrides -- --ignored
```

The fixture advertises tap, natural scrolling, button areas and clickfinger support. The test checks the five setters against the defaults River announces and verifies keyboard repeat rate and delay through replacement and reset. It checks for duplicate requests after an unchanged reload.
