# Configuration Reference

Stile reads `$XDG_CONFIG_HOME/stile/config.toml` (falling back to `~/.config/stile/config.toml`), overridable with `--config <path>`. Unknown fields (`#[serde(deny_unknown_fields)]`), unknown keysyms, duplicate normalized chords, and invalid XKB maps fail validation. On live `stile reload`, failed validation keeps the active configuration intact.

## Top-Level Keys

| Key | Type | Default | Notes |
| --- | --- | --- | --- |
| `version` | integer | required (`1`) | Schema version; must be `1`. |
| `mod` | string | `"Super"` | Primary modifier (`Super`/`Logo`/`Mod4`, `Alt`/`Mod1`, `Mod3`, `Mod5`). |

## `[keyboard]`

- `warp` (bool, default `true`): Default pointer warp policy for eligible keyboard navigation/focus actions.
- `xkb_rules`, `xkb_model`, `xkb_layout`, `xkb_variant`, `xkb_options` (optional strings): Compiled locally with `xkbcommon` and uploaded to River via `river_xkb_config_v1`. Note: `custom:hyper` must exist in the host XKB database (`examples/config.toml` validates when the host compiles or ignores unknown option flags via `xkbcommon`).
- `repeat_rate` (i32 >= `0`), `repeat_delay` (i32 >= `0`): Keyboard repeat parameters (`rate = 0` disables key-binding repeat).

## `[mouse]` & `[cursor]`

- `mouse.focus_follows_mouse` (bool, default `true`): Ordinary new windows open on the display under the pointer, even if its workspace is empty. If the pointer display is unknown, Stile uses its normal focus-based placement. Dialogs follow their parent.
- `mouse.move` (string, default `"Mod+LeftButton"`), `mouse.resize` (string, default `"Mod+RightButton"`): Distinct pointer chords (`LeftButton`, `RightButton`, `MiddleButton`).
- `cursor.theme` (optional string), `cursor.size` (u32 > `0`, default `24`), `cursor.warp_on_new_window` (bool, default `false`: warp cursor to the center of newly mapped windows that take focus).

## `[touchpad]`

Applies to detected libinput touchpads and restores device defaults on reload if omitted:

- `tap` (optional bool), `natural_scroll` (optional bool)
- `tap_button_map` (`"lrm"` | `"lmr"`), `click_method` (`"none"` | `"button_areas"` | `"clickfinger"`), `clickfinger_button_map` (`"lrm"` | `"lmr"`).

## `[session]`

Executed asynchronously with direct `execve` semantics (array argv, no implicit shell/glob/tilde expansion):

- `exec` (`Vec<Vec<String>>`): Runs once on initial desktop startup (guarded by `!had_existing_windows` and a per-Wayland-session `exec.ran` marker; never replayed on reload, re-adoption, or `--session nested`).
- `exec_always` (`Vec<Vec<String>>`): Runs on desktop startup and every successful `reload` (never on failed reload or `--session nested`).

## `[bindings.press]` & `[bindings.release]`

Map `"Mod+Key"` chords to `{ command = { op = "...", ... }, warp = <bool>, repeat = <bool>, cleanup = <bool>, wait_for_modifiers = <bool> }`:

- `repeat = true` is valid only in `[bindings.press]` (stopped on release, `stop_repeat`, lock, passthrough, or seat removal).
- Release-only chords consume the physical press without running an action.
- `cleanup = true` is valid only in `[bindings.release]` with a matching chord in `[bindings.press]`; it arms when the paired press succeeds and runs once on release, lock transition, seat removal, or session exit (never twice).
- `wait_for_modifiers = true` runs a release binding only after both the chord’s main key and all its configured modifiers are up, in either order. Other modifiers do not matter. It defaults to `false` and requires River’s xkb bindings protocol v3. This setting cannot be used without modifiers, with `cleanup = true`, or on the passthrough recovery chord. Pending actions are discarded on reload, lock, entering passthrough, or removal of the originating seat.
- On reload, retired held chords stay alive (disabled for new presses) until physically released so paired cleanup actions still run.
- `[bindings].passthrough_chord`: Explicit exit/toggle chord for passthrough mode (defaults to configured `bindings_passthrough` press chord(s), or `"Mod+Shift+Escape"`).

For example, send the lock signal after releasing both `l` and `Mod`:

```toml
[bindings.release]
"Mod+l" = { command = { op = "spawn", argv = ["killall", "-USR1", "swayidle"] }, wait_for_modifiers = true }
```

### Migrated Configuration & Intentional Omissions

See [examples/config.toml](file:///home/user/stile/examples/config.toml), [examples/display.sh](file:///home/user/stile/examples/display.sh), [examples/stile-portals.conf](file:///home/user/stile/examples/stile-portals.conf), and [examples/stile.desktop](file:///home/user/stile/examples/stile.desktop). In `examples/config.toml`, `Mod+l` is intentionally omitted from directional focus (`bindings.press`) to preserve the release-only `Mod+l` lock binding without conflict.

## `[[window_rules]]` & `[[outputs]]`

- `window_rules`: `{ app_id = "<string>", floating = <bool> }` applied on window creation (reload does not refilter existing windows).
- `outputs`: Array of `OutputConfigPatch` (`name`, `enabled`, `position`, `mode = { width, height, refresh_mhz }`, `scale`, `transform`, `adaptive_sync`). Applied via `zwlr_output_manager_v1` `test()`/`apply()` batch with nonnegative coordinate normalization. CLI output overrides persist across hotplug until `stile reload` clears them.
