# CLI and IPC

Use `stile run [--config PATH]` to start the manager and `stile check [--config PATH]` to validate a configuration.

The client accepts `get`, `subscribe`, `request`, `reload` and `exit`. `stile get outputs` reports logical output names, workspace assignment, focus, full rectangles and usable rectangles. A request accepts the same tagged JSON command as a binding. Use `--json -` to read it from standard input. Global `--socket PATH` selects a session and `--warp true|false` overrides command pointer warping.

```sh
stile request --json '{"op":"workspace","target":4}'
stile request --json '{"op":"output_focus","direction":"right"}'
stile subscribe modifiers workspace
```

The [command enum](../src/command.rs) defines all command variants and their fields.

`stile get layout` reports workspace tile order, axis, master fraction and floating window IDs. `stile request --json '{"op":"split","axis":"toggle"}'` rotates the master/stack layout of the focused workspace. Land a tile before or after another with the configured move binding. Resize the one divider with the configured resize binding.

## JSON Envelopes

Request:

```json
{"version":1,"id":1,"command":{"op":"focus","direction":"left"},"warp":true}
```

Response (`ok: true` / `ok: false`):

```json
{"version":1,"id":1,"ok":true,"instance":"stile-123","revision":4,"result":{"changed":true}}
{"version":1,"id":1,"ok":false,"instance":"stile-123","revision":4,"error":{"code":"locked","message":"session is locked"}}
```

Subscription events use `{"version":1,"instance":"...","revision":n,"event":"<name>","data":{...}}` (max request size `256 KiB`; slow subscribers exceeding `64` queued lines are dropped).
