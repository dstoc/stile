# Stile

A Rust Wayland window manager client of River (`0.5.2`), separating pure layout/focus/workspace policy from River compositor protocol execution and desktop session integration.

## Requirements

- Rust `1.98.1` (pinned via [rust-toolchain.toml](file:///home/user/stile/rust-toolchain.toml))
- River `0.5.2` (`river_window_manager_v1` v6, `river_xkb_bindings_v1` v3, `river_layer_shell_v1` v1, `river_input_management_v1`, `river_xkb_config_v1`, `river_libinput_config_v1`)
- Desktop tools per [examples/](file:///home/user/stile/examples): `kitty`, `fuzzel`, `swayidle`, `swaylock`, `swaync`, `richclip`, `grimshot`, `xdg-desktop-portal-wlr`

## Build & Verify

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- config check --config examples/config.toml
```

In this repository's local headless test setup (see [agent-environment.md](file:///home/user/stile/agent-environment.md)), integration tests spawn `/opt/tools/river-out/bin/river` (`WLR_BACKENDS=headless WLR_RENDERER=pixman`) across isolated temporary runtime directories. Hardware-specific workflows (physical laptop touchpad button maps, custom XKB symbol `custom:hyper` hardware key presses, and portal screen-share dialogs) require live hardware qualification.

## Running

Desktop session (see [examples/stile.desktop](file:///home/user/stile/examples/stile.desktop)):

```sh
river -c "stile run --session desktop"
```

Nested development session (skips desktop env import and `exec`/`exec_always`):

```sh
stile run --session nested --config examples/config.toml
```

## Documentation & Size Budget

- [Architecture](docs/architecture.md)
- [Configuration Reference](docs/configuration.md)
- [CLI & IPC Reference](docs/cli.md)
- Stile uses **5,997 production code lines**. The 25 Rust files account for 5,983 and the display helper adds 14. The largest production file is 606 physical lines. [Counting method](docs/architecture.md#code-size)
