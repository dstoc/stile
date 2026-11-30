# Window-policy core

River owns Wayland clients, output discovery, input delivery and rendering. Stile retains the split-tree, navigation, floating and workspace model under `src/model/`. The existing model computes the scene used by both presentation and queries. The branch removes the restart checkpoint.

The adapter in `src/river/` listens to River's window-manager and XKB binding protocols and to `wl_output` names. Window-manager events feed model state. A manage cycle applies queued commands, proposes dimensions, updates fullscreen state, and reconciles focus and key grabs. A render cycle shows and orders visible surfaces, positions them and clips tiled clients that exceed the allocation. The entire output rectangle is available for layout. Each seat receives the configured press chords. The compositor's lock events gate ordinary input commands.

The command schema supplies the types for both TOML key bindings and JSON requests. The socket keeps the line-based protocol, per-user permissions and record bounds. The CLI sends one command and reads one response. There is no subscription stream in this profile.

The branch has 4,433 counted production lines and 4,772 physical Rust lines. The largest production file is `src/model/policy.rs` at 769 physical lines.
