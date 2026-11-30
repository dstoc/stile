# Stile Architecture

Stile is a Wayland window manager client of River (`0.5.2`, `river_window_manager_v1` v6) written in Rust (`edition = 2024`, toolchain `1.98.1`). River owns display scanout, DRM/VKMS/headless backends, input devices, layer-shell surfaces, clipboard/data-control, lock rendering, and Xwayland; Stile owns workspace/tree layout, focus and pointer-interaction policy, TOML configuration, IPC control, and session lifecycle coordination.

## Module Map

- [src/model/](../src/model/mod.rs) — Pure in-memory policy state (`DesktopState`), weighted split trees (`tree.rs`), workspace assignment and output hotplug parking (`workspaces.rs`), directional navigation/move/wrap (`navigation.rs`), floats and global stash (`floating.rs`), command/rule policy and warp scheduling (`policy.rs`), JSON restart checkpoint/reconcile (`checkpoint.rs`), and JSON query formatting (`query.rs`). All workspaces share an indexed tree arena. Each workspace stores its root and each tiled window stores its leaf handle. Moving a tile across workspaces keeps its handle. Navigation, frame planning and pointer hit testing share a geometry traversal. A divider drag captures both neighbors and their original weights, and checks that the same pair is still adjacent before applying motion.
- [src/interaction.rs](../src/interaction.rs) — Pointer move/resize grab state machine, tiled drag center/edge drop previews, and ancestor divider capture.
- [src/river/](../src/river/mod.rs) — Event loop (`calloop` + `calloop-wayland-source`) driving River Wayland protocols:
  - [objects.rs](../src/river/objects.rs) declares the Wayland interfaces, their supported versions and which globals are required for startup.
  - [dispatch.rs](../src/river/dispatch.rs): Wayland registry and window, output, seat and pointer events. Each `SeatProxyEntry` owns its layer-shell and XKB objects, binding slots, focus deferral and applied cursor theme.
  - [manage.rs](../src/river/manage.rs): Manage/render phase sequencing (`manage_finish` / `render_finish`), SSD + clip boxes, fullscreen transient-dialog demotion, live reload, and delayed pointer warp. During manage, Stile builds one ordered frame plan from the model. Render reuses that plan and incorporates new client dimensions for placement and clipping.
  - [bindings.rs](../src/river/bindings.rs): `river_xkb_bindings_v1` physical press/release tracking, held-binding retention across reload, `calloop::timer` repeat, single-fire armed cleanup, modifier watch, and `river_layer_shell_v1` non-exclusive areas and focus deferral.
  - [input_ctl.rs](../src/river/input_ctl.rs): `river_input_manager_v1` repeat rate/delay, `river_xkb_config_v1` NUL-terminated sealed `memfd` keymap upload, `river_libinput_config_v1` touchpad settings, and `set_xcursor_theme`. Each touchpad setting tracks its device default and last override for reload and reset.
  - [output_ctl.rs](../src/river/output_ctl.rs): `zwlr_output_manager_v1` batch test/apply. Both phases resolve requested fields, saved session overrides and advertised state against the latest heads and serial, then validate the enabled layout and normalize its coordinates. The head, transaction and effective-output query share the same layout fields. Each advertised display mode belongs to the head that announced it. Soft power uses `zwlr_output_power_manager_v1`.
  - [preview.rs](../src/river/preview.rs): Compositor-positioned single-pixel drop-preview shell surface.
- [src/ipc.rs](../src/ipc.rs) — Local Unix stream socket (`0700` dir / `0600` socket), `256 KiB` request cap, ordered revisioned `subscribe` streams with `64`-message bounded outbound queue dropping slow subscribers. Subscribers share one encoded frame for each event. Each socket has its own readiness callback. A writable notification resumes pending replies, and a per-client read budget lets other ready sockets run.
- [src/config.rs](../src/config.rs), [src/command.rs](../src/command.rs), [src/cli.rs](../src/cli.rs) — Strict `version = 1` TOML parser/validator, press/release actions and passthrough membership indexed by normalized chord, typed `Command` model shared by TOML, JSON IPC and direct CLI commands. Command declarations supply typed arguments and model dispatch. Nested CLI groups map their subcommands onto those declarations.
- [src/session.rs](../src/session.rs) — Desktop and nested session policy, startup and reload hooks, activation environment import, and child process spawning and reaping. Hooks and spawned programs get their environment from the active session.

## Sequencing & Session Boundaries

- Window management mutations run inside River's manage phase (`on_manage_start` -> `manage_finish`) and surface geometry/stacking/visibility/clipping commit during render (`on_render_start` -> `render_finish`). IPC reads (`get`, `subscribe`) answer immediately outside manage; output configuration runs asynchronously via `zwlr_output_manager_v1` `test` then `apply`.
- IPC mutations and keyboard repeats share a manage queue. On session exit the event loop stays alive until River has processed the request and ended the session.
- Restart checkpoints borrow workspace lists and window metadata for serialization. On restore, Stile reconciles the saved placements against the windows and outputs River currently advertises.
- `SessionMode::Nested` skips global D-Bus/systemd environment import, `session.exec`, and `session.exec_always`.
- When locked (`SessionLocked`), Stile drains armed `cleanup = true` release bindings once, cancels active grabs/repeats, disables normal key/pointer bindings, and restricts IPC to read queries and narrow output-power wake actions.

## River 0.5.2 Baseline Limitations

- River `0.5.2` does not emit window manager events for `xdg-activation` requests on existing windows; newly launched apps focus normally on active workspaces, while focusing an already-running window requires explicit focus (`stile focus --window <id>`).
- River `0.5.2` does not advertise `zwp_keyboard_shortcuts_inhibit_manager_v1`; `capabilities.shortcuts_inhibit` is reported `false`, and shortcut suppression uses manual `bindings passthrough`.

## Code Size

The count includes nonblank, noncomment lines in all 25 Rust files under `src/`, including macro definitions and their invocations. These contribute **5,983 code lines** out of 6,540 physical lines. The largest production file has 606 physical lines. [manage.rs](../src/river/manage.rs)

The display helper contributes **14 code lines** out of 15 physical lines, bringing the total to **5,997** against the 6,000-line target. [display.sh](../examples/display.sh)
