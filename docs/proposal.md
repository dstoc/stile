Status: revised design, 24 November 2026. No Stile implementation is included.

# 1 Purpose and requirements

Stile is a small Rust window manager for a Linux Wayland desktop. It replaces the user's Sway window-management workflow while keeping existing applications and desktop utilities.

The Rust implementation targets **6,000 production lines**. The **10,000-line hard cap includes all Stile-owned production code**, including the CLI and companion helpers. Independently maintained dependencies are outside this budget. The goal is a useful, understandable daily driver; a small demonstration that omits essential integration does not satisfy it.

The required experience is:

- Hierarchical horizontal and vertical tiling, directional focus and movement, parent-container selection, workspaces and fullscreen.

- Floating windows equal in importance to tiled windows: toggle individual windows, remember floating geometry, move and resize with Mod+mouse.

- Mod+mouse split resizing and tiled rearrangement, plus keyboard rearrangement.

- Multiple monitors, independent visible workspaces, relative and directional workspace/window movement, wrapping workspace navigation, output modes and exact refresh rates, rotation, scaling, positioning, adaptive sync, batched configuration and power control.

- Native equivalents of follow-focus, toggle-floats and swap-outputs.

- Focus follows mouse (hover focus) by default, alongside pointer warping enabled by default for keyboard bindings, with overrides.

- No Stile-rendered window titles, borders, shadows or animations.

- TOML configuration with startup-only and startup-and-reload commands (`exec` and `exec_always`); a CLI with ordinary arguments for simple commands, JSON for complex input, and JSON results/events.

- Existing launcher, notification, clipboard (including primary selection), idle, locking, screenshot and recording workflows; a complete migrated configuration with explicit intentional omissions.

Tabbed/stacked layouts and Sway/i3 compatibility are excluded. The project name remains **Stile**.

## Principles

Keep the maintained implementation small. Treat keyboard and mouse, and tiling and floating, as equal ways to work. Make supported operations available to scripts. Reuse independently maintained infrastructure. Add abstractions only when they solve a present problem. Protect correctness and useful tests when reducing scope.

# 2 Foundation decision

**Implement Stile as a Rust window-management client of River, using River 0.5.0 as the initial verified baseline. Do not implement a Smithay compositor.**

Modern River separates window-management policy from its compositor. Its protocol exposes window geometry, visibility, focus, bindings and interactive pointer operations. River retains application protocol handling, rendering, input routing, hardware backends and locking. Ordinary application rendering and input do not pass through Stile. This division is explicitly supported by upstream. [R1](https://github.com/riverwm/river/blob/v0.5.0/README.md) [R2](https://isaacfreund.com/blog/river-window-management/)

Stile's policy and CLI remain Rust programs. River is an installed dependency that supplies the compositor and hardware integration. The explicit requirements do not require Stile to own those layers.

| Approach | Decision |
| - | - |
| Rust WM using River | Selected: Stile owns the behaviour that distinguishes the project and reuses a maintained compositor. |
| New Smithay compositor | Technically credible, but makes hardware, protocol and presentation integration Stile's responsibility. Poor fit for this code cap. |
| Fork an existing full compositor | Imports substantial maintained code and another project's policies; copied code counts toward the cap. |
| Controller or scripts around Sway | Useful for customization, but leaves the desired window-management policy inside Sway. |
| Separate River and Smithay backends | Excluded: no present requirement justifies maintaining both. |

## Verified baseline and dependencies

The inspected River tag is `v0.5.0`, commit `cc4a291b2b9375fe3d5fe5a64b6f510b463f888b`. Its window-management interface is version 6. Build against that release's XML and verify required globals/versions at startup. Fail with a capability error if the WM interface is missing or already owned. Do not confuse modern River with river-classic or its older layout-generator protocol. [R1](https://github.com/riverwm/river/blob/v0.5.0/README.md) [R3](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-window-management-v1.xml)

Use `wayland-client`, `wayland-scanner`, `calloop` and `calloop-wayland-source`; add the needed standard/wlr client bindings, `serde`, `toml`, `serde_json`, `clap`, logging and XKB support. Use an established D-Bus client for the narrow logind bridge. Vendor River's MIT-licensed protocol XML with its notices intact and generate bindings reproducibly. River remains a separate GPL-3.0-only installed dependency; Stile does not copy its compositor implementation or maintain Rust bindings to wlroots. A real Rust River implementation demonstrates the binding approach. [R1](https://github.com/riverwm/river/blob/v0.5.0/README.md) [R4](https://github.com/roblillack/canoe/blob/v0.6.2/src/protocol.rs)

Pin the Stile dependency lockfile and protocol snapshot. Later compatible River releases may be qualified through the same tests; compatibility is checked through protocol capabilities, not merely a version string.

River is an external installed dependency. Its inspected release requires Zig 0.16 and wlroots 0.20 when built from source. Prefer a suitable packaged build; include a reproducible installation recipe when one is unavailable. `cargo install` of Stile alone does not install a complete graphical session. Use River's integrated Xwayland when X11 support is needed; do not add Xwayland-satellite. [R1](https://github.com/riverwm/river/blob/v0.5.0/README.md)

# 3 Architecture and ownership

Use one Rust package with a library and a `stile` executable. `stile run` runs the WM; other subcommands control it. Separate modules are sufficient; a plugin framework or collection of internal services is unnecessary.

| Component | Owns |
| - | - |
| Pure policy core | Split trees, window placement, selected containers, focus history, floats/stash, workspaces and logical output assignments |
| River adapter | Protocol objects, staged event batches, proposed dimensions, committed geometry, visibility/order, layer-shell integration |
| Interaction module | Bindings, move/resize state, drop targets, temporary feedback and pending pointer warp |
| Control/configuration | Typed commands, TOML validation, CLI, Unix socket, JSON queries and events |
| Session integration | Startup environment, narrow logind lid events, launching configured external programs |

The policy core must not depend on Wayland objects or D-Bus. River remains authoritative for observed surfaces, actual dimensions, outputs and lock state. Stile is authoritative for layout and workspace policy. Requested geometry and observed geometry are intentionally distinct.

One nonblocking event loop owns mutable WM state. Slow subprocesses and D-Bus waiting must not block it. A small D-Bus worker may send events into the loop; it does not mutate the model. Do not introduce an async runtime or actor framework solely to move state between components.

## River sequencing

Follow River's management/rendering protocol rather than implementing a second client-synchronization system. [R3](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-window-management-v1.xml)

1. Accumulate incoming compositor changes. Queue CLI actions and request a management cycle with `manage_dirty`.

2. At `manage_start`, reconcile removals, apply validated policy operations, and send allowed focus/configure/binding changes. Finish promptly.

3. At `render_start`, consume actual dimensions and determine positions, clipping, visibility and stacking. Send `render_finish`.

4. Publish the committed Stile revision and corresponding results/events.

Never wait synchronously for an application to resize. River owns configure negotiation and timeouts. A later actual-size change updates observed geometry without rebuilding the logical layout.

A logical transaction is not a promise that monitors with different refresh rates scan out at the same instant.

# 4 Window management model

## State and invariants

Use an ordered, weighted **n-ary split tree**, with horizontal or vertical splits and stable node IDs. Each child record contains both its node ID and its weight; avoid parallel child/weight vectors.

A window occupies exactly one policy location: a tiled leaf, a workspace's floating list, or the global stash. Fullscreen is a presentation state of an existing window, not a second ownership location. Closed windows are removed from every index, focus history and pending operation.

Each workspace stores its tree, floating order and focus history. Desktop state stores workspaces, output assignments, the stash and current selection. Use River's unique window identifier for programmatic targeting; do not identify windows by PID, title or a reused small integer. Node IDs are specific to a Stile instance. [R3](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-window-management-v1.xml)

Keep **selected container** separate from **keyboard-focused window**. Selecting a parent retains focus on its most recently focused descendant. Tree operations act on the selected container; explicit window operations act on the focused leaf. `focus child` returns toward that leaf. Floating windows have no selectable split parent. Move, reorder, resize, and send a selected subtree to another workspace or output as a unit. Floating, fullscreen and close remain leaf operations in v1; there is no separate composite floating/fullscreen container representation.

Required invariants include acyclic trees, positive finite weights, unique window ownership, visible/eligible keyboard focus, and at most one visible output per workspace.

## Layout and insertion

Allocate integer rectangles in logical compositor coordinates. Divide each split using its weights with deterministic remainder distribution, so child rectangles exactly cover the parent. Do not add gaps or decoration offsets.

New ordinary windows join the focused workspace beside the keyboard-focused leaf, including when its parent is selected. `split next horizontal|vertical` sets a one-shot insertion axis; otherwise use the existing parent axis, defaulting to horizontal for a root insertion. `split horizontal|vertical|toggle` changes the selected split, or the focused leaf's parent; with a single window it changes the next insertion axis.

Use common primitives to detach a subtree, insert beside a target, reorder/swap, move to another workspace, and adjust a divider. Reordering siblings retains their weights. A new split divides the destination allocation equally; other sibling allocations retain their relative weights.

Remove empty splits and collapse redundant single-child splits. Do not flatten meaningful nested groups solely because their axes match.

## Focus and keyboard movement

Focus follows mouse by default and is a mandatory v1 feature, preserving the supplied Sway configuration's behaviour. On a pointer-enter event into an eligible visible window, focus it without raising it if observed pointer movement indicates a genuine crossing. Clicking also focuses and raises floating windows; leaving a window without entering another retains focus. Track the previous observed pointer position, the entered window and the most recent deliberate warp destination. Do not let a stationary-pointer layout change, a Stile-generated warp, or a concurrent explicit focus command override the intended focus. Suppress hover focus during interactive grabs, session lock and exclusive layer-shell focus. Process focus changes at River management boundaries; River does not identify the cause of pointer-enter events or emit a management cycle for all motion, so use observed positions rather than claiming perfect motion attribution. In particular, crossing into an empty output or moving within an already-entered window need not generate a new management cycle; explicit navigation remains available. Test these interactions during foundation qualification. Existing River window managers implement hover focus, including [Notion-River](https://github.com/Marenz/notion-river) and [Laguna](https://tangled.org/mtmn.name/laguna). [R3](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-window-management-v1.xml) [R16](https://github.com/swaywm/sway/blob/master/sway/config.c)

Directional focus considers eligible visible windows in the current tiled/floating layer. Rank candidates by overlap perpendicular to the direction, then directional edge distance, perpendicular distance and stable ID. If there is no local candidate, consider the neighbouring output using the same geometric ordering. The explicit tiled/floating focus toggle restores that layer's most recent eligible window. Enable directional focus wrapping by default: search in the requested direction within the current layer and eligible neighbouring output first; if no candidate is found, wrap within the current layer on the current workspace to the opposite edge, using perpendicular overlap and stable ordering. A sole eligible window is a no-op.

Directional movement operates on the selected tiled subtree. If the directional target is an adjacent sibling under a parent with the matching axis, swap sibling order while retaining each child's weight. Otherwise insert beside the directional target using the mouse edge-drop primitive. Exclude the selected subtree and its ancestors/descendants from targets. Crossing an output edge moves to the workspace visible there; with no target or neighbouring output, return unchanged. Moving a floating window changes its position by a fixed logical step; explicit send commands move it between workspaces or outputs.

Closing requests a graceful application close for the focused/targeted window. It does not kill a process inferred from metadata or close every descendant of a selected group.

## Floating windows and application behaviour

Toggle a window between tiling and floating. Remember its last floating rectangle and a tiling return anchor. If the anchor no longer exists, use the current insertion rule. A newly floated window uses a sensible centred rectangle within the usable output area.

Floating windows retain their relative stacking order. Translate and clamp remembered geometry when changing outputs; preserve logical size where it fits. Ensure a window can be manipulated even if its preferred minimum size exceeds the output.

Float transient toplevel dialogs with their parent workspace by default. Apply exact app-ID rules, including `google-chrome`, when a new window's initial identity becomes known; a late metadata update must not undo a user's manual placement. Floating transient families move and stash together.

Honour fullscreen requests for visible windows and valid user-driven move/resize requests. New ordinary windows on the active workspace may take focus; hidden-family dialogs remain hidden. Explicitly advertise fullscreen capability only; window-menu, maximize and minimize requests are unsupported in v1. Stashing remains an explicit Stile operation.

River 0.5.0 ignores xdg-activation requests for existing windows and exposes no corresponding WM event. Consequently, a launcher or notification may not bring an already-running application's window forward. Accept this limitation for v1; provide explicit CLI focus by window ID and adapt personal launch helpers where needed. Do not claim an activation policy that the protocol cannot implement. [R8](https://github.com/riverwm/river/blob/v0.5.0/river/Server.zig)

## Fullscreen and decoration policy

Use River's native per-output fullscreen and inform the application of its state. Preserve the normal tiled/floating placement for exit. Exit sends `exit_fullscreen`, `inform_not_fullscreen`, restored dimensions and restored position in the same management sequence, avoiding undefined exit geometry. [R3](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-window-management-v1.xml) Distinguish the desired fullscreen presentation from River's native fullscreen mode, allowing the special transient-dialog case below without changing the application's fullscreen state.

Ordinary popup menus remain available. Explicitly focusing an unrelated window on the same output exits fullscreen. A transient toplevel dialog belonging to the fullscreen window is different: keep the parent's application-visible fullscreen state, temporarily leave River's native fullscreen mode, explicitly size and position the parent to the full output, hide unrelated windows on that output, and stack the dialog above the parent. Focus the dialog. When the last related dialog closes, restore native fullscreen and parent focus if the parent is still visible and fullscreen is still requested. This avoids the native fullscreen layer occluding separate toplevels. Layer-shell surfaces may behave differently during this temporary presentation; qualify panel/launcher behaviour in M0. Use the same tree, visibility and stacking primitives, not a separate compositor. If the pinned River implementation cannot render this correctly, document the limitation before accepting a fallback that exits fullscreen. [R3](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-window-management-v1.xml) [R5](https://github.com/riverwm/river/blob/v0.5.0/river/WindowManager.zig)

Request server-side decoration where supported, and render no permanent decoration. An application that only supports client-side decoration can retain its own controls; Stile cannot guarantee removal of UI drawn by the application. [R3](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-window-management-v1.xml)

# 5 Mouse interaction and pointer warping

## Required gestures

| Gesture | Tiled window | Floating window |
| - | - | - |
| Mod + left drag | Rearrange the leaf through a drop target | Move |
| Mod + right drag | Resize adjacent split boundaries | Resize from a chosen edge/corner |

Begin operations using River's pointer-grab mechanism. Its motion is cumulative from the operation start: calculate from the initial snapshot, not by repeatedly adding the reported delta. [R3](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-window-management-v1.xml)

For tiled dragging, keep the tree unchanged until release. A centre drop swaps the two leaves; an edge drop inserts beside the target with that edge's axis. Reuse a matching parent or wrap the destination in a new split. Dropping on an empty output inserts into its visible workspace. Do not implement edge-dwell switching to invisible workspaces. When a float move ends and its centre is on a different display, move it and its floating descendants to that display's visible workspace. Keep the dropped rectangle; a centre outside all displays or in overlapping displays does not transfer ownership.

Use a small, input-transparent shell surface for the placement preview. It needs no text, font renderer, screenshot texture or permanent borders.

For split resizing, choose sides from the initial pointer position relative to the window centre. For each axis, capture the nearest ancestor with an adjustable divider on that side. Retain those dividers throughout the drag; at most one divider per axis changes. Resizing floats similarly fixes the moving edge/corner and opposite anchor at button-down.

Escape cancels without scheduling a keyboard-default warp. Source destruction, invalidated topology or output removal cancels safely against current live state; cancellation must not restore a closed window from an old snapshot. Finish the River pointer operation and remove feedback on every exit path.

## Client size constraints

Keep the allocated tile rectangle separate from the client's actual dimensions. Clients can decline exact sizes or respond late. Clip oversized tiled content to its allocation and show the background in unused space. Prefer application min/max hints when feasible, but do not make an infeasible sum of minimum sizes corrupt or stall the desktop. A zero-area allocation stays in the tree but is hidden and ineligible for focus; do not use zero dimensions or a zero-sized clip as a substitute for hiding. [R3](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-window-management-v1.xml)

## Warp contract

Every keyboard binding inherits `keyboard.warp = true`; a binding can override it. The supplied/default launch, media, lock and power bindings explicitly disable warping. Ordinary typing is not a Stile binding.

Mouse actions and application-driven focus changes never schedule a warp. CLI actions default to no warp and support `--warp`/`--no-warp`. The explicit `cursor warp` command always requests one. A failed or unchanged action does not warp.

Normal warp targets use the resulting focused leaf's visible committed rectangle; an empty workspace uses the output centre. Workspace swapping uses the destination output centre, matching the script when invoked by its keyboard binding. Selecting a parent still targets its focused descendant.

Store at most one pending warp. After the action's rendering sequence, request one subsequent management cycle and warp using the latest committed geometry. A newer keyboard operation supersedes it. Cancel it on observed pointer displacement or pointer interaction, target invalidation, a Stile grab, session lock or exclusive layer-shell focus. Mark the expected warp destination for the next observation so that an enter caused by that warp does not change keyboard focus, including when swapping outputs warps to an output centre that lies over another window. Consume this marker on the next relevant observation; do not impose a timed hover-focus lockout that discards subsequent real crossings. Pointer positions are observed at management boundaries; Stile does not claim to detect motion that returns to the same coordinates between observations.

River only permits `pointer_warp` in a management sequence; do not send it from a render callback. Do not wait for a slow client beyond River's own synchronization. Stile does not claim to observe every application pointer constraint; those remain River's responsibility. [R3](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-window-management-v1.xml)

# 6 Floating stash and multiple monitors

## Global accumulating stash

Preserve the supplied `toggle-floats.sh` behaviour:

1. If the current workspace contains floating windows, append all of them and their floating transient families to the global stash, even if it already contains windows.

2. Otherwise restore every live stashed window onto the current workspace and clear the restored stash entries.

3. Retain relative order and geometry, adapting it to the destination usable area, and focus the most recently used restored float.

4. An empty stash is a successful no-op.

Use River hide/show. Do not unmap the applications or create a special workspace. Stashed parents' new dialogs remain stashed. Stashing is a convenience, not a privacy boundary.

Expose `floats toggle`, `floats stash`, `floats restore` and a query showing visible/stashed membership.
`floats restore --window <id>` restores only the selected float and its stashed transient family onto the active workspace.
Focus the selected window and leave unrelated stash entries unchanged.

## Workspaces

Workspace numbers are global positive integers; the supplied configuration uses 1–10. Each workspace belongs to one active logical output, or is parked while none exists. Each active logical output shows one workspace; a physically connected but disabled display is not an active logical output.

An unseen workspace number is created on the focused output. An existing workspace is activated on its assigned output, whether previously hidden or visible there. Moving it to another output is separate. When a visible workspace leaves an output, activate that output's most recently used inactive workspace, or create the lowest unused number. Next/previous workspace commands traverse existing numbers assigned to the current output in ascending/descending order and wrap. Moving the selected leaf/subtree to next/previous uses the same cycle, relative to its source workspace and output; a single-workspace cycle is a no-op. Sending a window/subtree does not follow it unless requested; focus is repaired on the source.

Moving a workspace preserves its identity, tree, floats and focused descendant, while recalculating geometry for the destination. Support named destinations and directional destinations (left/right/up/down), using the same output-neighbour selection as directional monitor focus. Moving a visible workspace activates it on the destination, preserving focus when the moved workspace was focused, and selects a replacement on the source. No adjacent output is an unchanged result.

Automatically remove empty, non-visible workspaces after each completed policy transaction, after focus and output assignments have been repaired. Retain visible empty workspaces; retain formerly visible parked workspaces while all outputs are absent so the desktop can recover. The global stash does not require an empty source workspace to persist. Numbered shortcuts recreate a removed workspace when needed.

## Workspace swap

`stile outputs swap-workspaces [OUTPUT_A OUTPUT_B]` exchanges only the two visible workspaces, not display modes or every workspace assigned to the monitors.

With exactly two active outputs, the pair is implicit. With fewer than two, return an unchanged success. With more than two, require the pair. Preserve the previously focused workspace and leaf. Reflow both layouts and apply the exchange as one logical update.

The keyboard binding inherits warping and uses the focused workspace's destination output centre. A script wanting the same pointer movement uses `--warp`.

## Hotplug and power

On output removal, cancel affected interactions and migrate its workspaces to the focused surviving output, or the first surviving output by stable name. Preserve global focus on the same window where possible, making its workspace visible on the fallback. With no outputs, retain and park all workspace state.

Remember each evacuated workspace's former output. On reconnection, return only inactive workspaces that have not been explicitly reassigned or used since evacuation. Never unexpectedly move the currently focused workspace. Manual use clears the automatic-return marker.

Soft power-off is separate from disabling/disconnecting an output. Idle blanking preserves topology, workspace ownership and focus.

## Display configuration

Use the wlr output-management test/apply protocol for advertised modes, integer-millihertz refresh rates, scale, logical arrangement, output transforms (normal, 90, 180, 270 and protocol-supported flipped variants), and adaptive sync (VRR); use output-power-management for blanking. River supplies these server implementations. Stile supplies the client, validation and policy. Adaptive sync is requested explicitly and its actual hardware/protocol outcome is reported; never claim it is enabled merely because the request was sent. [R6](https://github.com/riverwm/river/blob/v0.5.0/river/OutputManager.zig)

Use one automatic policy owner: Stile's configured output settings. CLI changes are session overrides, retained across hotplug until reload clears them. External profile scripts may call Stile's CLI; do not run a competing Kanshi policy simultaneously. Keep the existing host-specific display script as the policy entry point if desired, using `exec_always` to run it after startup/reload; do not add host conditionals to TOML.

Positions describe relative logical placement. Normalize a complete layout to a nonnegative common origin and expose the effective coordinates. Validate the arrangement against the selected River/Xwayland build. River 0.5.0 rejects negative coordinates with Xwayland enabled, so the earlier negative-y example cannot be sent unchanged. [R6](https://github.com/riverwm/river/blob/v0.5.0/river/OutputManager.zig)

Support partial single-output objects and multi-output arrays in TOML/JSON. Omitted properties retain the existing effective values (or the already established desired override for a temporarily absent output). Merge all requested changes against the complete advertised layout and test/apply once, not one modeset per output. Reject duplicate output names in a batch and report unsupported modes, transforms, scaling or adaptive sync. Track protocol success, failure or cancellation asynchronously. A failed request reports actual surviving state; it must not falsely report an all-or-nothing rollback. Reject a deliberate configuration that disables the last output; use soft power-off for blanking. Physical removal of all outputs remains supported.

# 7 TOML configuration

Use `$XDG_CONFIG_HOME/stile/config.toml`, falling back to `~/.config/stile/config.toml`, with `--config` override and a schema version.

One typed `Command` model serves bindings, JSON requests and the CLI adapter. TOML embeds structured commands; it does not parse command strings or emulate a shell. Use one binding form, with command, warp override, repeat option and an optional release-cleanup marker.

An illustrative, syntactically valid excerpt:

```toml
version = 1
mod = "Super"

[keyboard]
warp = true
xkb_options = "ctrl:nocaps,custom:hyper"

[mouse]
focus_follows_mouse = true
move = "Mod+LeftButton"
resize = "Mod+RightButton"

[cursor]
theme = "Adwaita"
size = 24

[touchpad]
tap = true
natural_scroll = true
tap_button_map = "lrm"
click_method = "clickfinger"
clickfinger_button_map = "lrm"

[session]
exec = [
    ["systemctl", "--user", "start", "richclipd.service"],
    ["systemctl", "--user", "start", "swaync.service"],
]
exec_always = [
    ["sh", "-c", "exec \"$HOME/.config/stile/display.sh\""],
    ["systemctl", "--user", "restart", "swayidle.service"],
]

[bindings.press]
"Mod+h" = { command = { op = "focus", direction = "left" }, repeat = true }
"Mod+Shift+h" = { command = { op = "move", direction = "left" }, repeat = true }
"Mod+a" = { command = { op = "focus_parent" } }
"Mod+s" = { command = { op = "split", axis = "toggle" } }
"Mod+Shift+Space" = { command = { op = "floating", mode = "toggle" } }
"Mod+Space" = { command = { op = "focus_layer", layer = "other" } }
"Mod+minus" = { command = { op = "floats", mode = "toggle" } }
"Mod+plus" = { command = { op = "outputs_swap_workspaces" } }
"Mod+bracketright" = { command = { op = "workspace", target = "next-on-output" } }
"Mod+bracketleft" = { command = { op = "workspace", target = "prev-on-output" } }
"Mod+Shift+bracketright" = { command = { op = "move_to_workspace", target = "next-on-output" } }
"Mod+Shift+bracketleft" = { command = { op = "move_to_workspace", target = "prev-on-output" } }
"Mod+Ctrl+Shift+Up" = { command = { op = "workspace_move_to_output", direction = "up" } }
"Mod+Shift+Escape" = { command = { op = "bindings_passthrough", mode = "toggle" }, warp = false }
"Mod+Shift+e" = { command = { op = "spawn", argv = ["swaynag", "-t", "warning", "-m", "End the Wayland session?", "-B", "Yes, exit Stile", "stile exit"] }, warp = false }
"Mod+Return" = { command = { op = "spawn", argv = ["kitty"] }, warp = false }
"Mod+equal" = { command = { op = "spawn", argv = ["ut", "start"] }, warp = false }

[bindings.release]
"Mod+l" = { command = { op = "spawn", argv = ["killall", "-USR1", "swayidle"] }, warp = false }
"Mod+equal" = { command = { op = "spawn", argv = ["ut", "stop"] }, warp = false, cleanup = true }

[[window_rules]]
app_id = "google-chrome"
floating = true
```

The complete migrated configuration must carry over all numbered and relative workspace shortcuts (including moving a window/subtree to next/previous), arrow and h/j/k/l navigation and movement without introducing a conflict with the release-only Mod+l lock chord, directional workspace-to-output movement, fullscreen, close, exit confirmation, lock, screenshots, recording, launcher/clipboard, volume, playback and brightness. Preserve intentional omissions rather than silently assigning a conflicting shortcut. Repetitive bindings need no configuration macros.

Execute argv arrays directly with PATH lookup. There is no implicit expansion of `~`, variables, pipes or `&&`. Shell behaviour requires an explicit shell, for example `["sh", "-c", "exec \"$HOME/chrome\""]`. Startup commands follow the same rule.

Validate unknown fields, duplicate normalized key chords, keysyms, command shapes and output/input values. Compile the XKB map before installation. The user's `custom:hyper` definition must exist on the host; Stile does not invent it.

Use River's physical-key press/release tracking, including releasing Mod before the bound key. Register the union of press and release chords; release-only bindings consume the matching press without executing an action or forwarding it to the client. Repeat only explicitly repeatable bindings: enable for navigation, movement and the volume/brightness adjustment keys, not toggles, lock or ordinary process launches. On reload, disable retired bindings for new presses but retain held bindings and their original release action until release, so `ut stop` is not lost. [R7](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-xkb-bindings-v1.xml)

A release marked `cleanup = true` is armed by its successfully dispatched paired press. Run it once on release or cancellation by lock/device loss/session teardown, then clear it. A later physical release does not run it twice. Ordinary release-only bindings are not cleanup actions.

River 0.5.0 lacks the `zwp_keyboard_shortcuts_inhibit_manager_v1` server global, so automatic application-requested shortcut inhibition cannot be implemented solely by Stile. Provide a manual binding-passthrough toggle (default recovery chord Mod+Shift+Escape, configurable) and CLI control: suspend ordinary Stile keyboard/mouse bindings and modifier-driven bar reveal while enabled, retain an escape chord, preserve session locking, and expose the mode through queries/events. River's built-in VT switching remains available and is not bypassable. When a later qualified River release supports automatic inhibition, honour it; do not fork River solely for this feature. See [protocol support](https://wayland.app/protocols/keyboard-shortcuts-inhibit-unstable-v1) and [River input initialization](https://github.com/riverwm/river/blob/v0.5.0/river/InputManager.zig).

## Reload semantics

`stile config check` performs offline parse/schema validation. `stile reload` builds a candidate, checks available capabilities, then installs new in-memory policy/bindings at a management boundary.

Syntax or semantic validation failure leaves the previous configuration active. Device/output changes are external asynchronous operations; distinguish desired settings from effective settings and return per-item outcomes if application partially fails. Do not promise a transaction spanning TOML, monitors, libinput and external processes.

Reload preserves window/workspace/stash state and never reapplies initial-placement rules to existing windows. It does not implicitly restart services; explicitly configured `exec_always` commands may do so. Cancel interactions affected by changed bindings and resolve held release actions.

No includes, embedded language, general variable expansion or arbitrary command chains are needed in v1. The two explicit lifecycle command lists are sufficient; more complex logic remains in external scripts using the CLI.

# 8 CLI and IPC

The CLI is a required interface, not a later debugging add-on. Every supported policy operation is available through it, including explicit window/container targets where meaningful.

Examples:

```sh
stile get state
stile get windows
stile get workspaces
stile get outputs
stile get tree
stile get focused
stile get floats
stile get config
stile get capabilities

stile focus left --warp
stile focus --window WINDOW_ID
stile focus parent
stile move right
stile split toggle
stile split next vertical
stile split resize --node NODE_ID --after CHILD_ID --delta 40
stile floating toggle
stile fullscreen toggle
stile close --window WINDOW_ID

stile workspace 3
stile workspace next-on-output
stile workspace prev-on-output
stile move-to-workspace 5
stile move-to-workspace next-on-output
stile move-to-workspace prev-on-output
stile workspace move-to-output DP-1
stile workspace move-to-output --direction up
stile output focus up

stile floats toggle
stile outputs swap-workspaces DP-1 DP-2 --warp
stile output power off
stile cursor warp focused

stile output configure --json - < output.json
stile outputs configure --json - < outputs.json
stile window geometry --window WINDOW_ID --json - < rectangle.json
stile place --json - < placement.json
stile request --json - < command.json
stile subscribe focus workspace output
stile bindings passthrough toggle
stile config check
stile reload
stile exit
```

Complex output configuration uses advertised mode dimensions and integer `refresh_mhz` rather than matching a floating-point refresh string. JSON and TOML output structures describe the same typed values. Both single-object and batch-array forms support optional `transform`, `scale`, `position`, `mode`, `enabled` and `adaptive_sync` fields. `name` identifies the output.

For example, `output.json` may contain the following illustrative configuration; real values must come from advertised modes:

```json
{"name":"eDP-1","transform":"normal","scale":1.0,"position":[0,0]}
```

The `ld` host's two-monitor arrangement is one batch (`stile outputs configure --json - < outputs.json`), preserving unspecified properties:

```json
[
  {"name":"HDMI-A-1","transform":"180","position":[0,0]},
  {"name":"HDMI-A-2","transform":"normal","position":[0,2160],"mode":{"width":3840,"height":2160,"refresh_mhz":143856}}
]
```

The single-output example above is the `sl4` host's configuration. Use the host-specific script with `exec_always` rather than embedding conditionals in TOML. The commented-out adaptive-sync setting can be enabled later by adding `"adaptive_sync":true` to the HDMI-A-2 object.

Floating geometry accepts a logical `{x,y,width,height}` rectangle and rejects tiled targets. Placement accepts `{node,target,edge}` to reparent a subtree beside a target. Divider resizing names an immediate child with a following sibling, validates the boundary, and adjusts it by a logical delta. These commands use the same primitives as mouse gestures; raw input injection is unnecessary.

## Transport and envelopes

Use a local Unix stream socket in an owned private directory below `$XDG_RUNTIME_DIR`, with directory mode 0700 and socket mode 0600. Use a path specific to the Wayland session. Export `STILE_SOCKET`; support `--socket`; never select an arbitrary newest socket.

Use newline-delimited UTF-8 JSON, one request and one response per record. Each request includes a protocol version and ID. Reject unknown versions/fields. Bound input records and queued output; a slow subscriber must never block a management cycle. Do not add networking, a message broker or a JSON-RPC framework.

Example request and result:

```json
{"version":1,"id":7,"command":{"op":"focus","direction":"left"},"warp":true}
{"version":1,"id":7,"ok":true,"instance":"INSTANCE_ID","revision":41,"result":{"changed":true}}
```

Example error:

```json
{"version":1,"id":7,"ok":false,"instance":"INSTANCE_ID","revision":41,"error":{"code":"not_found","message":"The target window is no longer managed"}}
```

The CLI wraps simple arguments or a JSON command object in this envelope. All data/mutation results and machine errors go to stdout as JSON; diagnostic logs go to stderr. Help remains human-readable. Exit status is zero on success, nonzero on rejected input, transport failure or failed operations.

Responses include a Stile instance ID and monotonically increasing revision. A subscription uses its own connection: register it and enqueue a snapshot at revision N in one event-loop operation, then send ordered change events. Reconnection gets a fresh snapshot; there is no replay database. Do not expose every raw pointer event.

Queries report requested allocation and observed content geometry separately, focused leaf and selected container separately, lock status, output state and stash membership. Titles remain useful metadata even though Stile does not render them.

## Meaning of success

- Layout/movement: Stile committed the logical operation and submitted its rendering update, not necessarily physical presentation on every output.

- Close: the close request was issued; an application may show a save dialog or decline.

- Spawn: process creation succeeded; a window need not have appeared.

- Output configuration: the output protocol's result and current effective state.

- A later application-size change is an event, not grounds to rewrite an earlier command result.

Invalid target/core operations leave policy unchanged. Do not automatically retry non-idempotent commands after a connection failure.

# 9 Desktop and session integration

River supplies the protocols, but Stile must establish the required policy and startup environment. Server capabilities were checked against the pinned release rather than inferred from the fact that River uses wlroots. [R8](https://github.com/riverwm/river/blob/v0.5.0/river/Server.zig)

| Workflow | Initial integration |
| - | - |
| Kitty and Chrome | Native Wayland; optional River Xwayland for other applications |
| Fuzzel, SwayNC, Slurp, wallpaper and Waybar | Bind River layer-shell integration before launching them |
| Richclip | Keep its existing multi-MIME data-control implementation; preserve primary selection for middle-click paste |
| Screenshot area-copy | Keep Grim, Slurp, wl-copy and the existing Grimshot area command |
| Local recording | Keep an external recorder; adapt the actual script to Stile queries where necessary |
| Browser/portal capture | Use xdg-desktop-portal-wlr plus the ordinary fallback portal |
| Locking and idle | Keep Swaylock and Swayidle |
| Audio and brightness | Keep pactl, playerctl and brightnessctl |
| Session exit confirmation | External swaynag (or equivalent layer-shell dialog), invoking `stile exit` only after confirmation |

## Layer shell and clipboard

Create River layer-shell objects for each output and seat. Use the reported non-exclusive area for normal tiling; set the focused output as the default for untargeted layer surfaces. Honour exclusive keyboard focus, suspend ordinary focus/warp actions while it is held, and restore eligible window focus when it ends. River otherwise closes layer surfaces when no WM opts into this integration. [R9](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-layer-shell-v1.xml)

Richclip uses wlr data-control, which River supplies. Validate text, HTML and image copy/restore. Do not replace multi-MIME behaviour with a plain-text approximation. [R10](https://github.com/dstoc/richclip/blob/main/richclip-wayland/src/capture.rs) River also supplies the primary-selection device manager; preserve ordinary selection and middle-click paste separately from clipboard history. Verify both across the user's applications. [R8](https://github.com/riverwm/river/blob/v0.5.0/river/Server.zig)

## Capture and portal

The user's exact `grimshot --notify copy area` path uses Slurp, Grim and wl-copy without querying Sway IPC. Other Grimshot modes may depend on Sway; compatibility is asserted only for the used path. [R11](https://github.com/OctopusET/sway-contrib/blob/master/grimshot/grimshot)

Provide a `stile-portals.conf` selecting the wlr backend for Screenshot/ScreenCast and a standard backend for other interfaces. Set `XDG_CURRENT_DESKTOP=stile` and import the real session's `WAYLAND_DISPLAY`, `DISPLAY` when present, `STILE_SOCKET` and `XDG_CURRENT_DESKTOP` into D-Bus activation and systemd user-service environments before launching dependent services. Clear or avoid inheriting a stale `SWAYSOCK`; do not impersonate Sway. Stile implements neither PipeWire nor a portal server. [R12](https://github.com/emersion/xdg-desktop-portal-wlr/blob/master/README.md)

## Hidden status bar

Preserve the supplied hidden-bar workflow using external Waybar. Use `position="bottom"`, `mode="hide"`, `start_hidden=true`, `on-sigusr1="show"`, `on-sigusr2="hide"` and `ipc=false`; these controls are verified in Waybar 0.16.0. [R17](https://github.com/Alexays/Waybar/blob/0.16.0/man/waybar.5.scd.in)

Expose River's modifier-watch state through Stile's revisioned subscription snapshot/events. A small session-owned bar adapter shows Waybar while Super is held and hides it on release, lock or manual shortcut passthrough. It targets its owned process/unit, not every Waybar process. Reassert desired visibility on adapter/bar restart so a lost toggle cannot leave the bar stuck. Signals are asynchronous; this does not promise display-frame synchronization.

Use a custom module for Stile workspace state and keep i3status as a continuous plain-text status module with `output_format="none"` and escaping enabled. Do not use Sway/classic-River IPC modules. Preserve status information and overall bar colours; i3status's per-segment colour metadata is not retained by this plain-text route. The adapter's code counts toward Stile's budget. No built-in bar or text renderer is introduced. [R19](https://i3wm.org/i3status/manpage.html)

## Locking idle and lid events

Keep Swayidle's existing idle timing: blank at 300 seconds, lock at 310 seconds, and power on after activity as appropriate. Explicit lock requests and lid-close should request locking immediately through the session's configured lock hook. Use Swayidle's before-sleep coordination and Swaylock readiness; output power-off is not proof that the session is locked. Retain `idlehint 1` so Swayidle updates logind's idle state.

River v0.5.0 does not expose lid-switch input. Use a small counted logind adapter, not another evdev/libinput owner. For the initial supported desktop platform, require systemd-logind 256 or newer for `LidClosed` change notifications. Subscribe before the initial property read, reconcile state, and re-read on every successful configuration reload and after resume/reconnect. On reload, explicitly reapply the configured action for the current lid state, matching `bindswitch --reload`. Close triggers the configured lock action; open requests output power on. Both lid actions operate while locked (`--locked` behaviour); they are narrow trusted session events, not a general exemption for locked keyboard bindings. Host logind policy still controls whether closing the lid suspends the laptop. [R13](https://github.com/systemd/systemd/blob/v256/src/login/logind-dbus.c) [R18](https://github.com/systemd/systemd/blob/v256/src/login/logind-button.c)

If the required desktop lid capability is absent, report that fact explicitly in capabilities/startup diagnostics; do not silently claim the original lid binding works. Nested mode does not require it.

## Startup and recovery

Install a desktop-session entry that starts River and `stile run --session desktop`. Development uses an explicit `--session nested`. Nested mode skips desktop service startup, the logind bridge and global D-Bus/systemd environment import. It also cannot configure the physical touchpad owned by its parent compositor.

Run configured lifecycle commands asynchronously after the WM socket, bindings, layer-shell integration and activation environment are ready. `[session].exec` runs once at initial graphical-session startup; `[session].exec_always` runs at initial startup and after each successful configuration reload, never after failed validation/application. Dispatch each list in order without waiting for long-running processes; use an explicit shell command for dependent sequences. Reload replies must not wait for a hook that calls Stile's IPC. Do not replay startup-only commands on WM re-adoption in the same River session. Use systemd user services for long-running SwayNC, Richclip and Swayidle; explicitly configured `exec_always` can restart a service or rerun display configuration. Do not build another process supervisor or start the same daemon both directly and as a service.

Configuration reload preserves the running desktop. Stile process failure is separate from compositor failure: River can retain application connections while a replacement WM attaches. V1 has no persistent workspace/tree/stash database. On re-adoption, sort active outputs by name and create numbered workspaces for them; place existing windows in stable-ID order on workspace 1, apply initial floating/transient rules and focus its first eligible window. Former stash membership cannot be recovered and those windows reappear. This intentionally lossy fallback preserves application access. Avoid automatic restart loops. `stile exit` explicitly ends the River session; normal WM termination does not. [R1](https://github.com/riverwm/river/blob/v0.5.0/README.md) [R3](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-window-management-v1.xml)

# 10 Security and failure behaviour

The privileged boundary is the user's graphical session. Native processes running as that user and trusted desktop utilities are not isolated from one another by Stile. Its socket must not be accessible to other users; it does not protect against a malicious process already running as the user.

River owns secure lock rendering, normal-client input isolation, output hotplug during lock and retention of lock state when the locker dies. It permits a replacement locker. Stile must still disable ordinary keyboard and pointer bindings when locked, cancel interactions/warps, and reject ordinary mutation/exec/exit requests through its CLI. Check lock state when queued commands execute, not only when they arrive. Allow the narrow output power/wake path, trusted lid lock/wake events, and safe status queries; there is no IPC unlock command. [R14](https://github.com/riverwm/river/blob/v0.5.0/river/LockManager.zig)

Only already-armed release cleanup is an exception: drain it before a Stile-originated lock request, or on the observed lock event for an externally initiated lock. It may therefore finish after lock acknowledgement, but cannot launch a newly matched shortcut. Clear the cleanup record before execution and ignore a later physical release.

A stash does not restrict capture or clipboard access. Locking does not erase Richclip's existing history. The lock guarantee covers physical output and normal input, not blanket revocation of capture: River's per-window capture path is separate from its locked display scene, so ongoing privileged capture is not promised to stop. Use existing portal/security-context mechanisms for sandboxed applications; Stile does not add a new per-application permission system. [R8](https://github.com/riverwm/river/blob/v0.5.0/river/Server.zig)

Handle stale window/output IDs as ordinary errors. Clean up destroyed Wayland objects and active grabs exactly once. Never block the WM on a subprocess, stalled IPC client or missing resize response. Log and expose device/output failures without corrupting the policy model.

# 11 Code budget and implementation order

## Measurement

Count production Rust with the counter in `scripts/all-checks.sh` after normal formatting. Include the WM, CLI, protocol adapter, config/session code, handwritten build logic and copied/adapted implementation. Stile-specific companion code counts even if moved into another crate or repository.

Exclude independently maintained dependencies, reproducibly generated protocol bindings, tests and fixtures, and example configuration scripts such as `examples/display.sh`. Report handwritten non-Rust production helpers separately and also charge them against the hard cap; moving logic into shell, templates or a private dependency is not a way around it.

The 6,000-line goal is a design budget, not a validated implementation estimate. A fresh token-based count at Smithay commit `a38bb709a0400759b6a4fab6129e0f1dd72808c3` found 1,096 code lines in Smallvil's Rust source and 8,618 in Anvil's. That uses the Pygments Rust lexer to count physical lines containing non-comment/non-whitespace tokens. These are example sizes, not a lower bound or a forecast for Stile. Upstream describes Anvil as a testing ground, not a production backend library. [R15](https://github.com/Smithay/smithay/blob/a38bb709a0400759b6a4fab6129e0f1dd72808c3/GETTING_STARTED.md)

## Allocation

These allocations guide design; they are not promises about finished size.

| Area | Goal LOC |
| - | -: |
| Tree, geometry, focus and workspace policy | 1,400 |
| Floating windows, stash and fullscreen | 500 |
| Keyboard and pointer interactions | 900 |
| River adapter and layer-shell integration | 900 |
| TOML, device and output configuration | 800 |
| CLI, IPC, queries and events | 900 |
| Session/lid/lifecycle integration | 300 |
| Temporary interaction feedback | 300 |
| **Total** | **6,000** |

Measure each milestone. At 6,000, review remaining mandatory work and remove unnecessary machinery. At 8,000, require a written remaining-code budget before accepting additional scope. A production implementation above 10,000 fails this proposal's acceptance criteria. Do not remove correctness checks or tests to manufacture compliance.

## Milestones

| Milestone | Deliverable and gate |
| - | - |
| M0: Foundation qualification | Pin River/bindings; run a small existing/reference client in nested and real desktop sessions; verify capability matrix, lid platform and utility compatibility. Demonstrate required protocol operations, including hover focus with keyboard warps and stationary-pointer layout changes, fullscreen transient dialogs and manual shortcut passthrough, before building the full policy. |
| M1: Policy and control | Pure tree/workspace model, typed commands, initial JSON CLI/socket, TOML parsing; invariant tests. |
| M2: Working interaction | Tiling, floats, fullscreen/dialog policy, parent selection, mouse resizing/rearrangement, temporary feedback, hover focus, default warp and stash. |
| M3: Multiple outputs | Workspace moves/swaps, mixed geometry, relative/directional workspace operations, output rotation/VRR/batch test/apply/power, hotplug and parked-state recovery. |
| M4: Desktop integration | Layer-shell focus, original XKB/touchpad settings, held/release-only bindings, repeat, exec/exec_always, activation environment, services, lock/idle/lid, clipboard and capture. |
| M5: Daily-driver qualification | Deliver the complete migrated Sway configuration and documented intentional omissions; test the user's real hardware and existing workflows, run failure/soak checks, complete size audit and documentation. |

CLI support and meaningful tests grow with each milestone. Desktop compatibility is checked early, not discovered after spending the whole budget. A foundational incompatibility fails M0 and triggers a revised proposal; it does not authorize quietly adding a second compositor backend.

# 12 Verification and acceptance

Test the pure model with generated sequences of insert, close, move, resize, float, stash, workspace and output operations. Check invariants after every step. Include adversarial sequences such as target destruction during a drag and restoring floats onto smaller outputs.

Use focused protocol integration tests for management/render ordering, delayed or refused client sizes, held release bindings, bounded IPC and subscription ordering. Avoid screenshot-only tests for properties that can be asserted from state.

Required observable checks:

- Deliver a complete working `config.toml` migrated from the supplied Sway configuration, together with the host-specific display configuration equivalent and any required desktop utility configuration. Account for every source binding/setting, identifying intentionally excluded tabbed/stacked layouts, permanent decorations and incompatible Sway-specific syntax. Existing personal helper scripts are treated as known entry points; no further inspection of their implementations is required.

- Keyboard and mouse operations preserve unique ownership and the selected/focused distinction. Moving a selected parent moves its whole subtree; floating, fullscreen and close apply to the focused leaf. Directional focus wraps at the edge when no neighbouring candidate exists.

- Resizing nested splits keeps its chosen boundaries; reversing a drag restores initial geometry within rounding.

- Stash floats on workspace 1, stash more on 2, restore on 3: every live float appears exactly once on 3. New stashed-family dialogs stay hidden.

- Swap differently sized monitors: workspace identity and focused leaf remain correct; keyboard warp reaches the destination output centre. Cycle and send windows to next/previous workspaces in both directions, including wrapping; move a whole workspace directionally and prune empty invisible workspaces without losing windows.

- Hovering across visible tiled/floating windows and populated outputs transfers keyboard focus without a click or auto-raise. Keyboard focus and workspace swaps retain their intended target after warping; stationary-pointer layout changes do not steal focus when no displacement is observed. Subsequent real boundary crossings restore ordinary hover focus. Observed pointer displacement or interaction cancels a pending warp; lock, grabs and exclusive layer-shell focus suppress hover focus.

- Release Mod before the `ut` key, reload while it is held, or lock through Stile/an external locker: the armed matching stop action runs once, including after a later physical release. Verify release-only Mod+l consumes its press, locks on release, and repeatable navigation/media bindings repeat without repeating toggles or one-shot launches.

- A slow/refusing application and a non-reading IPC subscriber cannot stall the desktop.

- Invalid configuration preserves the active config; refused output changes report effective state accurately. Verify `exec` runs only at first session startup and `exec_always` at startup and each successful reload; neither runs on a failed reload. Confirm the display script can call IPC without deadlock. Test the `ld` and `sl4` settings, including 143856 mHz, 180-degree rotation, placement, scale, batch application and adaptive sync when supported.

- Multi-monitor lock, locker death/replacement, hotplug and power cycling reveal no normal desktop content on physical outputs or ordinary management shortcuts. Armed cleanup runs once without re-enabling bindings. Check current lid state on reload and lid open/close while locked; preserve the logind idle hint.

- Nested tests cannot lock the parent session or overwrite its activation environment.

- Original custom XKB and both touchpad button maps work on real hardware.

- Kitty, Chrome, launcher, notifications, hidden Waybar, Richclip multi-MIME, Grimshot area-copy, the actual recorder and a portal screen-share session work. Existing-window activation limitations are documented and personal helpers are adapted where needed. Verify primary selection/middle-click paste, exit confirmation (cancel leaves the session running), fullscreen transient-dialog presentation and recovery, and manual binding passthrough with a working recovery chord. Verify the session activation environment contains the correct Stile socket and display values.

- Disconnect/reconnect outputs during drags and with no outputs remaining: windows remain recoverable.

- Complete an extended real-work session and repeated suspend/resume/hotplug cycles without WM crashes, leaked objects or lost input.

- All required production code stays at or below 10,000 lines; the 6,000-line goal and any measured overrun are documented.

Nested testing verifies much of the policy and protocol adapter. It cannot certify physical display modes, GPU compatibility, lid behaviour or touchpad settings.

## Excluded work

No tabbed/stacked layouts, permanent decorations, animation system, built-in bar/launcher/notifications/locker, compositor renderer, Sway/i3 emulation, embedded scripting, plugins, multiple seats, arbitrary remote control, persistent session database, or generic display-profile engine.

# 13 Remaining qualification inputs

The architecture and behaviour above are decided. Two material inputs remain for implementation qualification:

- **Target desktop:** the effective GPU/output modes and scales, installed River/wlroots/logind versions, custom XKB files and suspend/lid setup must be checked on the user's machine. Source inspection cannot establish hardware compatibility.

- **Finished size:** 6,000 lines is a target and 10,000 is an acceptance limit. No source audit can prove the final size before implementation; milestone measurements determine whether the design actually fits.

This proposal is supported by source/protocol inspection and focused source-count and configuration-syntax checks. It does not claim a built Stile system, a running River/Stile integration, or successful tests on the user's hardware.

# Evidence references

- [River 0.5.0 foundation, dependencies and licences](https://github.com/riverwm/river/blob/v0.5.0/README.md); [upstream architecture explanation](https://isaacfreund.com/blog/river-window-management/).

- [Pinned window-management protocol](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-window-management-v1.xml); [Rust generated-binding example](https://github.com/roblillack/canoe/blob/v0.6.2/src/protocol.rs).

- [Fullscreen scene placement](https://github.com/riverwm/river/blob/v0.5.0/river/WindowManager.zig); [output configuration and power](https://github.com/riverwm/river/blob/v0.5.0/river/OutputManager.zig).

- [Binding press/release semantics](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-xkb-bindings-v1.xml); [server globals, activation and capture behaviour](https://github.com/riverwm/river/blob/v0.5.0/river/Server.zig).

- [Layer-shell policy requirements](https://github.com/riverwm/river/blob/v0.5.0/protocol/river-layer-shell-v1.xml); [Richclip data-control implementation](https://github.com/dstoc/richclip/blob/main/richclip-wayland/src/capture.rs).

- [Grimshot source](https://github.com/OctopusET/sway-contrib/blob/master/grimshot/grimshot); [portal integration instructions](https://github.com/emersion/xdg-desktop-portal-wlr/blob/master/README.md).

- [logind LidClosed notification contract](https://github.com/systemd/systemd/blob/v256/src/login/logind-dbus.c); [lid-event notification implementation](https://github.com/systemd/systemd/blob/v256/src/login/logind-button.c); [River lock state machine](https://github.com/riverwm/river/blob/v0.5.0/river/LockManager.zig).

- [Smithay's example guidance](https://github.com/Smithay/smithay/blob/a38bb709a0400759b6a4fab6129e0f1dd72808c3/GETTING_STARTED.md); [pinned Smallvil source](https://github.com/Smithay/smithay/tree/a38bb709a0400759b6a4fab6129e0f1dd72808c3/smallvil/src); [pinned Anvil source](https://github.com/Smithay/smithay/tree/a38bb709a0400759b6a4fab6129e0f1dd72808c3/anvil/src).

- [Sway's inherited focus defaults](https://github.com/swaywm/sway/blob/master/sway/config.c); [Waybar visibility configuration](https://github.com/Alexays/Waybar/blob/0.16.0/man/waybar.5.scd.in); [i3status output formats](https://i3wm.org/i3status/manpage.html).

