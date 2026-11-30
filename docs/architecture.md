# Desktop policy experiment

River reports windows, logical outputs, seat events and input bindings to a single-threaded calloop client. Stile handles keyboard and pointer actions in the manage phase and commits visibility, stacking and geometry in the render phase. `model` holds the master/stack layouts, floating windows, focus history, workspace assignments and stash. `interaction` computes drag previews and divider resizing. `river` reconciles them with compositor objects.

The session launcher owns app startup and activation environment. A separate display client owns width, height, transform, scale, placement and power. Stile consumes River's resulting output rectangles. Input device configuration belongs to a separate River input client. Stile keeps Mod chords, modifier observation, press/release cleanup, pointer move and resize bindings, hover focus, optional pointer warps and binding repeat.

Live config reload preserves the desktop. Restarting the WM process reconstructs its initial layout from River's existing windows. A hot binary restart with checkpoint restoration is outside this variant.

`FlatLayout` stores the master axis, fraction and ordered tile IDs for each workspace. Pointer previews and rendering both call `compute_layout`. The master gets the configured fraction of the primary axis and stack boundaries divide the perpendicular axis using cumulative integer arithmetic. A single tile fills the usable rectangle.
