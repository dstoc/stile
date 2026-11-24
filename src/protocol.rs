//! Generated Wayland protocol bindings for River 0.5.x and wlroots extensions.

macro_rules! river_protocol {
    ($mod_name:ident, $xml_path:literal $(, [$($imports:path),*])?) => {
        #[allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables)]
        #[allow(non_upper_case_globals, non_snake_case, unused_imports, clippy::all)]
        pub mod $mod_name {
            use wayland_client;
            use wayland_client::protocol::*;
            $($(use $imports::{*};)*)?

            pub mod __interfaces {
                use wayland_client::protocol::__interfaces::*;
                $($(use $imports::{__interfaces::*};)*)?
                wayland_scanner::generate_interfaces!($xml_path);
            }
            use self::__interfaces::*;

            wayland_scanner::generate_client_code!($xml_path);
        }
    };
}

river_protocol!(
    river_window_management_v1,
    "protocol/river-window-management-v1.xml"
);
river_protocol!(
    river_xkb_bindings_v1,
    "protocol/river-xkb-bindings-v1.xml",
    [crate::protocol::river_window_management_v1]
);
river_protocol!(
    river_layer_shell_v1,
    "protocol/river-layer-shell-v1.xml",
    [crate::protocol::river_window_management_v1]
);
river_protocol!(
    river_input_management_v1,
    "protocol/river-input-management-v1.xml"
);
river_protocol!(
    river_xkb_config_v1,
    "protocol/river-xkb-config-v1.xml",
    [crate::protocol::river_input_management_v1]
);
river_protocol!(
    river_libinput_config_v1,
    "protocol/river-libinput-config-v1.xml",
    [crate::protocol::river_input_management_v1]
);

pub use wayland_protocols::wp::cursor_shape::v1::client as cursor_shape;
pub use wayland_protocols::wp::single_pixel_buffer::v1::client as single_pixel_buffer;
pub use wayland_protocols::wp::viewporter::client as viewporter;
pub use wayland_protocols::xdg::shell::client as xdg_shell;
pub use wayland_protocols_wlr::output_management::v1::client as wlr_output_management;
pub use wayland_protocols_wlr::output_power_management::v1::client as wlr_output_power_management;
