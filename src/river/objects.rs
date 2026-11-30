//! Wayland objects used by the adapter. Request-only objects share a no-op dispatcher.
use crate::protocol::*;
use std::collections::BTreeMap;
use wayland_client::protocol as core;
use wayland_client::{Proxy, QueueHandle, globals::GlobalList};

macro_rules! objects {
    ($( $family:ident { $( $module:ident::$proxy:ident $( { $($extra:tt)* } )?
        $( toggles { $($name:ident: $on:ident/$off:ident),+ } )?
        $( ($ignore:ident) )? $(optional($handle:ident, $version:literal))?
        $(required($required:ident, $range:expr))?; )* } )+) => {
        $($(
            pub(super) use $family::$module::{$proxy $(, $($extra)*)?};
            $(impl $proxy {
                $(pub(super) fn $name(&self, enabled: bool) {
                    if enabled { self.$on() } else { self.$off() }
                })+
            })?
            $(wayland_client::delegate_noop!(super::RiverApp: $ignore $proxy);)?
        )*)+
        pub(super) struct Globals {
            $($($(pub(super) $handle: Option<$proxy>,)? $(pub(super) $required: $proxy,)?)*)+
        }
        impl Globals {
            pub(super) fn bind(list: &GlobalList, qh: &QueueHandle<super::RiverApp>)
                -> Result<(Self, BTreeMap<&'static str, u32>), String> {
                let mut versions = BTreeMap::new();
                $($($(
                    let $required = list.bind(qh, $range, ())
                        .map_err(|e| format!("missing {}: {e}", $proxy::interface().name))?;
                )?)*)+
                $($($(
                    let $handle = list.bind(qh, 1..=$version, ()).ok();
                    versions.insert($proxy::interface().name, 0);
                )?)*)+
                list.contents().with_list(|all| for global in all {
                    if let Some(version) = versions.get_mut(global.interface.as_str()) {
                        *version = global.version;
                    }
                });
                let objects = Self { $($($($handle,)? $($required,)?)*)+ };
                versions.insert(RiverWindowManagerV1::interface().name, objects.wm.version());
                Ok((objects, versions))
            }
        }
    };
}

objects! {
    river_window_management_v1 {
        river_window_manager_v1::RiverWindowManagerV1 { EVT_WINDOW_OPCODE, EVT_OUTPUT_OPCODE, EVT_SEAT_OPCODE } required(wm, 4..=6);
        river_output_v1::RiverOutputV1;
        river_window_v1::RiverWindowV1 { Capabilities, Edges } toggles {
            set_visible: show/hide, set_informed_fullscreen: inform_fullscreen/inform_not_fullscreen
        };
        river_seat_v1::RiverSeatV1 { Modifiers };
        river_pointer_binding_v1::RiverPointerBindingV1 toggles { set_enabled: enable/disable };
        river_node_v1::RiverNodeV1 (ignore);
        river_shell_surface_v1::RiverShellSurfaceV1 (ignore);
    }

    core {
        wl_registry::WlRegistry;
        wl_output::WlOutput;
        wl_compositor::WlCompositor (ignore) required(compositor, 4..=6);
        wl_surface::WlSurface (ignore);
        wl_region::WlRegion (ignore);
        wl_buffer::WlBuffer (ignore);
        wl_seat::WlSeat (ignore);
    }

    single_pixel_buffer {
        wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1 (ignore) required(single_pixel, 1..=1);
    }

    viewporter {
        wp_viewporter::WpViewporter (ignore) required(viewporter, 1..=1);
        wp_viewport::WpViewport (ignore);
    }

    river_layer_shell_v1 {
        river_layer_shell_v1::RiverLayerShellV1 (ignore) optional(layer_shell, 1);
        river_layer_shell_output_v1::RiverLayerShellOutputV1;
        river_layer_shell_seat_v1::RiverLayerShellSeatV1 { Event as LayerFocus };
    }

    river_xkb_bindings_v1 {
        river_xkb_bindings_v1::RiverXkbBindingsV1 (ignore) optional(xkb_bindings, 3);
        river_xkb_binding_v1::RiverXkbBindingV1 { Event as KeyEvent } toggles { set_enabled: enable/disable };
        river_xkb_bindings_seat_v1::RiverXkbBindingsSeatV1;
    }

    river_xkb_config_v1 {
        river_xkb_config_v1::RiverXkbConfigV1 { KeymapFormat, EVT_XKB_KEYBOARD_OPCODE } optional(xkb_config, 3);
        river_xkb_keyboard_v1::RiverXkbKeyboardV1;
        river_xkb_keymap_v1::RiverXkbKeymapV1;
    }

    river_libinput_config_v1 {
        river_libinput_config_v1::RiverLibinputConfigV1 { EVT_LIBINPUT_DEVICE_OPCODE } optional(_libinput_config, 2);
        river_libinput_device_v1::RiverLibinputDeviceV1 { ClickMethods, Event as LibinputEvent };
        river_libinput_result_v1::RiverLibinputResultV1;
    }

    river_input_management_v1 {
        river_input_manager_v1::RiverInputManagerV1 { EVT_INPUT_DEVICE_OPCODE } optional(_input_manager, 2);
        river_input_device_v1::RiverInputDeviceV1 { Type as InputDeviceType };
    }

    wlr_output_management {
        zwlr_output_configuration_v1::ZwlrOutputConfigurationV1 { Event as ConfigEvent };
        zwlr_output_head_v1::ZwlrOutputHeadV1 { AdaptiveSyncState, EVT_MODE_OPCODE };
        zwlr_output_mode_v1::ZwlrOutputModeV1;
        zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1 (ignore);
        zwlr_output_manager_v1::ZwlrOutputManagerV1 { EVT_HEAD_OPCODE } optional(output_manager, 4);
    }

    wlr_output_power_management {
        zwlr_output_power_v1::ZwlrOutputPowerV1 { Mode as WlrPowerMode };
        zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1 (ignore) optional(power_manager, 1);
    }
}
