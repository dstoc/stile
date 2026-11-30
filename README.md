# Stile master/stack experiment

Each workspace has an ordered list of tiles. Its first tile gets the master area. The remaining tiles divide the stack equally. Floating windows occupy a separate layer. River 0.5.2 handles display scanout and input.

```sh
cargo build --locked
stile check --config examples/config.toml
river -c "stile run"
```

The 19 production Rust files contain 5,553 nonblank, non-comment lines. There are no Stile-specific production helpers. The comparison base is PR #1 at `ec85535` with 9,160 production lines.

## Migration from PR #1

| Existing workflow | Master/stack branch |
| --- | --- |
| Nested split trees and individual weights | Each workspace retains its own master fraction and axis. Super + right drag adjusts the master fraction. Super + left drag reorders a tile or moves it to another visible workspace. |
| Tree JSON, setting trees and the next split | Use `stile get layout` for tile IDs in order and `split` for workspace orientation. Returning a floating window to tiling appends it. |
| Host-specific `[[outputs]]`, display shell helper and display subcommands | Set modes, transforms and positions using a Wayland display client such as wlr-randr or kanshi. Stile observes the active logical layout. Mode enumeration, hardware power state, normalized positions, session overrides and the last-output guard are outside Stile. |
| Display blanking from swayidle | Send power requests through a separate Wayland output-power client such as wlopm. |
| Touchpad and XKB configuration | Channel is a separate River input client with hotplug and config reload. It documents XKB options, keyboard repeat, natural scroll, tap and click method. Its documented settings do not establish equivalents for Stile's two configurable button maps. Migration of physical devices requires testing on hardware. [Channel](https://codeberg.org/Sivecano/channel) |
| Cursor theme and size | Set client environment at session launch. The Stile per-seat compositor cursor override is removed. |
| Startup hooks, service environment, reload hooks | Use the River launch script or a user service for startup, D-Bus/systemd environment import and service supervision. Arrange explicit reload actions for services that need them. `stile reload` only updates WM policy. |
| Stateful WM binary restart | `stile reload` preserves workspaces. Process replacement loses Stile's layout, stash and focus history. |
| Shell commands for individual operations | Use `stile request --json` for mutations. `get`, `subscribe`, `reload`, and `exit` remain shortcuts. The supported JSON command names are shared with TOML key bindings. |

See the [CLI and IPC reference](docs/cli.md), [configuration reference](docs/configuration.md), [architecture](docs/architecture.md) and [example bindings](examples/config.toml).
