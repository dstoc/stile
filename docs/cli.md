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
  - `stile floats restore --window <id> [--instance <id>]` restores the selected stashed window to the active workspace and focuses it. It restores the stashed members of its transient family in their previous stacking order. Unrelated floats stay in the stash. Stile does not override application-modal input restrictions.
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

`get windows` identifies a stashed window by `placement: "stashed"` and `workspace: null`.
`get capabilities` reports `targeted_float_restore: true` when the running manager supports targeted restore.
Pass the snapshot's `instance` to reject the operation if the current manager reports a different instance ID.
An unavailable or non-stashed target, a locked session, exclusive layer focus, an active pointer grab, or no active workspace rejects the operation without changing the stash or focus.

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

## Watching workspaces on each output

Run `stile subscribe workspace output modifiers` to follow the desktop over one connection. The first record is a `snapshot` at the latest committed revision. Its `data` includes the state fields, `config_generation`, and both lists below. Topic filters apply to subsequent records.

| Event | Fields in `data` | When Stile sends it |
| --- | --- | --- |
| `workspace` | `focused_workspace`, `workspaces` | A workspace is allocated, pruned, reassigned, shown, hidden, or focused. |
| `output` | `focused_output`, `outputs` | An output appears, disappears, changes configuration, gains or loses focus, or changes visible workspace. The rows have the same fields as `stile get outputs`. |
| `modifiers` | `active_modifiers`, `mod_mask` | The held modifier bits change or a configuration reload changes the primary modifier. |

Each workspace row contains `number`, `output` (connector name or `null` while parked), and `visible`. Rows are ordered by workspace number. To display the workspaces on a monitor, select rows with its connector name and highlight the visible row. A monitor's visible workspace stays in the list even when empty.

Use `(active_modifiers & mod_mask) != 0` to check whether Mod is held.

Each event carries the complete current value of its fields. Replace the corresponding list when an event arrives. Several topics can change at the same revision, so process every record in order. Reconnecting gives you a fresh snapshot.
