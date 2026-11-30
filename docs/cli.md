# CLI & IPC Reference

Stile exposes a single `stile` binary combining the WM daemon, control CLI, and offline config validator. Control commands output single-line UTF-8 JSON and return exit code `0` when `ok: true` (`1` otherwise).

## Socket Discovery & Global Flags

Global flags accepted before subcommands:

- `--socket <path>`: Explicit Unix socket path.
- `--warp` / `--no-warp`: Force or suppress pointer warp for eligible commands (mutually exclusive).

Resolution order: `--socket` -> `$STILE_SOCKET` -> `$XDG_RUNTIME_DIR/stile-$WAYLAND_DISPLAY/stile.sock`. Directory permissions are enforced as `0700` and socket permissions as `0600`.

## Daemon & Integration Subcommands

- `stile run [--config <path>] [--session desktop|nested]` (default `desktop`)
- `stile config check [--config <path>]` (exits `0` with JSON summary or `1` with `invalid_config`)

## Control Subcommands

- **Queries (`stile get <what>`)**: `state`, `windows`, `workspaces`, `outputs`, `tree`, `focused`, `floats`, `config`, `capabilities`.
- **Window & Tree**:
  - `stile focus left|right|up|down|layer <tiled|floating|other>` or `stile focus --window <id>`
  - `stile move left|right|up|down`
  - `stile split horizontal|vertical|toggle`, `stile split next <horizontal|vertical>`
  - `stile floating [toggle|on|off] [--window <id>]`
  - `stile fullscreen [toggle|on|off] [--window <id>]`
  - `stile close [--window <id>]`
  - `stile window geometry --window <id> --json <json|->`
  - `stile tree set [--workspace <num>] --json <json|->` (atomic replacement matching `stile get tree` schema using leaf `window` IDs and optional positive finite `weight`s; requires exact set of tiled windows on the target workspace)
- **Workspaces & Floats**:
  - `stile workspace <num|next-on-output|prev-on-output>`
  - `stile workspace move-to-output [OUTPUT] [--direction left|right|up|down]`
  - `stile move-to-workspace <num|next-on-output|prev-on-output> [--follow]`
  - `stile floats [toggle|stash|restore]`
- **Outputs**:
  - `stile output focus left|right|up|down`
  - `stile output power on|off [OUTPUT|*]`
  - `stile output configure --json <json|->` (single `OutputConfigPatch`)
  - `stile outputs configure --json <json|->` (batch array of `OutputConfigPatch`)
  - `stile outputs swap-workspaces [OUT1 OUT2]` (accepts 0 or 2 output names)
- **Cursor, Mode, Raw IPC & Lifecycle**:
  - `stile cursor warp focused`
  - `stile bindings passthrough [toggle|on|off]`
  - `stile request --json <json|->` (arbitrary tagged `Command` JSON, e.g. `{"op":"spawn","argv":[...]}`)
  - `stile subscribe [TOPIC...]` (topics: `focus`, `workspace`, `output`, `window`, `modifiers`, `lock`, `passthrough`, `config`; streams initial `snapshot` then ordered events)
  - `stile reload`
  - `stile restart [--binary <path>]` (checkpoints workspaces, split trees, floats, stash, fullscreen, and focus, then re-execs in place without re-running `session.exec` or `session.exec_always`)
  - `stile exit`

Output configuration keeps earlier session overrides for fields omitted from a later patch. A successful apply records the merged settings, and reload clears them. Every configuration must leave at least one output enabled.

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
