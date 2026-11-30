# CLI and IPC in the core experiment

```sh
stile run --config ~/.config/stile/config.toml
stile get outputs
stile get state
stile request --json '{"op":"floating","mode":"toggle"}'
stile request --json '{"op":"outputs_swap_workspaces"}'
stile request --json '{"op":"spawn","argv":["kitty"]}'
```

`get` accepts `state`, `windows`, `workspaces`, `outputs`, `tree`, `focused`, `floats` and `config`. Window handles are scoped to the lifetime of the Wayland objects in this session. Output queries contain the logical layout.

Use `request --json` to send a single tagged command. The available operations and fields are defined by [the command enum](../src/command.rs). The socket accepts newline-delimited JSON envelopes with `version`, `id`, `command` and optional `warp`. For example:

```json
{"version":1,"id":7,"command":{"op":"focus","direction":"left"}}
```

Pass `--socket PATH` before a client subcommand, set `STILE_SOCKET`, or use the socket discovered from `XDG_RUNTIME_DIR` and `WAYLAND_DISPLAY`.
