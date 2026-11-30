# Stile window-policy core with mouse gestures

This branch experiments with a smaller policy client for River 0.5.2. It retains the original split-tree and navigation model, workspaces on multiple outputs, floating windows and the stash, transient dialogs, fullscreen, hover focus, keyboard warping, modifier-drag move and resize, window rules and JSON commands.

```sh
cargo build --release --locked
river -c 'stile run --config ~/.config/stile/config.toml'
stile get workspaces
stile request --json '{"op":"workspace","target":2}'
```

The command line has three entry points, `run`, `get` and `request`. Key bindings execute on press. The branch drops drag preview overlays and client-initiated move/resize, keyboard release/repeat/cleanup and modifier observation, layer-shell integration, output mode and power control, input-device configuration, session hooks, live reload, checkpoint restart and the IPC subscription stream. Session setup and hardware or layer-shell policy are outside the scope of this experiment.

The source contains 4,554 production code lines across 16 Rust files, down from 9,160 on PR #1. The comparison excludes tests, comments, blank lines and vendored protocol definitions. The [original proposal](docs/proposal.md) describes the larger baseline.

- [Configuration and example](docs/configuration.md)
- [CLI and IPC](docs/cli.md)
- [Architecture](docs/architecture.md)
