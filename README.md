# Stile

A Rust Wayland window manager client of River (`0.5.2`), separating pure layout/focus/workspace policy from River compositor protocol execution and desktop session integration.

## Requirements

- Rust `1.98.1` (pinned via [rust-toolchain.toml](file:///home/user/stile/rust-toolchain.toml))
- River `0.5.2` (`river_window_manager_v1` v6, `river_xkb_bindings_v1` v3, `river_layer_shell_v1` v1, `river_input_management_v1`, `river_xkb_config_v1`, `river_libinput_config_v1`)
- Desktop tools per [examples/](file:///home/user/stile/examples): `kitty`, `fuzzel`, `swayidle`, `swaylock`, `swaync`, `richclip`, `grimshot`, `waybar`, `i3status`, `xdg-desktop-portal-wlr`, `systemd-logind` (>= 256 for `LidClosed` property notifications)

## Build & Verify

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- config check --config examples/config.toml
```

In this repository's local headless test setup (see [agent-environment.md](file:///home/user/stile/agent-environment.md)), integration tests spawn `/opt/tools/river-out/bin/river` (`WLR_BACKENDS=headless WLR_RENDERER=pixman`) across isolated temporary runtime directories. Hardware-specific workflows (physical laptop touchpad button maps, custom XKB symbol `custom:hyper` hardware key presses, live logind 256+ suspend/lid-switch events, portal screen-share dialogs, and Waybar desktop rendering) require live hardware qualification.

## Running

Desktop session (see [examples/stile.desktop](file:///home/user/stile/examples/stile.desktop)):

```sh
river -c "stile run --session desktop"
```

Nested development session (skips desktop env import, logind bridge, and `exec`/`exec_always`):

```sh
stile run --session nested --config examples/config.toml
```

## Documentation & Size Budget

- [Architecture](file:///home/user/stile/docs/architecture.md)
- [Configuration Reference](file:///home/user/stile/docs/configuration.md)
- [CLI & IPC Reference](file:///home/user/stile/docs/cli.md)
- Measured production size: **9,596** Rust code lines across 23 files (**10,294** physical lines; largest handwritten file: 849 physical lines) plus **14** code lines in [examples/display.sh](file:///home/user/stile/examples/display.sh) = **9,610 total production code lines** (cap: 10,000; per-file cap: 1,000).
