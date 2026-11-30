# Stile desktop policy experiment

Stile manages window layout, focus, floating windows, pointer grabs, multiple outputs, numbered workspaces and JSON IPC on River 0.5.2. This branch measures the size of a window manager with separate display, device and session configuration.

```sh
cargo build --locked
stile check --config examples/config.toml
river -c "stile run"
```

The 19 production Rust files contain 6,170 nonblank, non-comment lines. There are no Stile-specific production helpers. The comparison base is PR #1 at `ec85535` with 9,160 production lines.

## Migration from PR #1

| Existing workflow | Desktop branch |
| --- | --- |
| Host-specific `[[outputs]]`, display shell helper and display subcommands | Set modes, transforms and positions using a Wayland display client such as wlr-randr or kanshi. Stile observes the active logical layout. Mode enumeration, hardware power state, normalized positions, session overrides and the last-output guard are outside Stile. |
| Display blanking from swayidle | Send power requests through a separate Wayland output-power client such as wlopm. |
| Touchpad and XKB configuration | Channel is a separate River input client with hotplug and config reload. It documents XKB options, keyboard repeat, natural scroll, tap and click method. Its documented settings do not establish equivalents for Stile's two configurable button maps. Migration of physical devices requires testing on hardware. [Channel](https://codeberg.org/Sivecano/channel) |
| Cursor theme and size | Set client environment at session launch. The Stile per-seat compositor cursor override is removed. |
| Startup hooks, service environment, reload hooks | Use the River launch script or a user service for startup, D-Bus/systemd environment import and service supervision. Arrange explicit reload actions for services that need them. `stile reload` only updates WM policy. |
| Stateful WM binary restart | `stile reload` preserves workspaces. Process replacement loses Stile's private split layout, stash and focus history. |
| Shell commands for individual operations | Use `stile request --json` for mutations. `get`, `subscribe`, `reload`, and `exit` remain shortcuts. The supported JSON command names are shared with TOML key bindings. |

See the [CLI and IPC reference](docs/cli.md), [configuration reference](docs/configuration.md), [architecture](docs/architecture.md) and [example bindings](examples/config.toml).
