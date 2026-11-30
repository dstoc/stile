# Core configuration

Stile reads an explicitly supplied TOML file or the standard `$XDG_CONFIG_HOME/stile/config.toml` path, falling back to `~/.config/stile/config.toml`. An absent default file selects the minimal configuration. A minimal file contains `version = 1`. Apply edits by starting a new Stile process.

The [example](../examples/config.toml) configures press bindings and a floating rule. Chords use XKB key names. `Mod` uses the top-level `mod` option, which defaults to Super. A binding contains a typed `command` and optional `warp`. Explicit passthrough-toggle bindings can leave passthrough mode.

`keyboard.warp` and `mouse.focus_follows_mouse` default to true. `cursor.warp_on_new_window` defaults to false. A window rule matches an `app_id` and can set `floating`. The parser rejects unknown fields and commands.

Hold the configured primary modifier and drag with the left button to move a window or with the right button to resize it. Dragging a tile onto the center of another swaps their positions. Dropping near an edge inserts the tile on that side. Resize begins from the corner nearest the pointer and can adjust both dimensions of a nested layout.
