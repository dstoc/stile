# Configuration Reference

Stile reads `$XDG_CONFIG_HOME/stile/config.toml` (falling back to `~/.config/stile/config.toml`), overridable with `--config <path>`. Unknown fields (`#[serde(deny_unknown_fields)]`), unknown keysyms, and duplicate normalized chords fail validation. On live `stile reload`, failed validation keeps the active configuration intact.

## Top-Level Keys

| Key | Type | Default | Notes |
| --- | --- | --- | --- |
| `version` | integer | required (`1`) | Schema version; must be `1`. |
| `mod` | string | `"Super"` | Primary modifier (`Super`/`Logo`/`Mod4`, `Alt`/`Mod1`, `Mod3`, `Mod5`). |

## `[keyboard]`

- `warp` (bool, default `true`): Default pointer warp policy for eligible keyboard navigation/focus actions.
- `repeat_rate` (i32 >= `0`), `repeat_delay` (i32 >= `0`): Stile binding repeat parameters (`rate = 0` disables key-binding repeat).

## `[mouse]` & `[cursor]`

- `mouse.focus_follows_mouse` (bool, default `true`)
- `mouse.move` (string, default `"Mod+LeftButton"`), `mouse.resize` (string, default `"Mod+RightButton"`): Distinct pointer chords (`LeftButton`, `RightButton`, `MiddleButton`).
- `cursor.warp_on_new_window` (bool, default `false`) moves the pointer to the center of a newly focused window.

## `[bindings.press]` & `[bindings.release]`

Map `"Mod+Key"` chords to `{ command = { op = "...", ... }, warp = <bool>, repeat = <bool>, cleanup = <bool> }`:

- `repeat = true` is valid only in `[bindings.press]` (stopped on release, `stop_repeat`, lock, passthrough, or seat removal).
- Release-only chords consume the physical press without running an action.
- `cleanup = true` is valid only in `[bindings.release]` with a matching chord in `[bindings.press]`; it arms when the paired press succeeds and runs once on release, lock transition, seat removal, or session exit (never twice).
- On reload, retired held chords stay alive (disabled for new presses) until physically released so paired cleanup actions still run.
- `[bindings].passthrough_chord`: Explicit exit/toggle chord for passthrough mode (defaults to configured `bindings_passthrough` press chord(s), or `"Mod+Shift+Escape"`).

## Window rules

Each `[[window_rules]]` entry matches an `app_id` and can set `floating` when the window first appears.
