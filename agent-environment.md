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
