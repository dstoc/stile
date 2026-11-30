use std::collections::{HashMap, HashSet};
use std::io::{Seek, Write};
use std::os::fd::AsFd;

use crate::protocol::river_window_management_v1::river_seat_v1::RiverSeatV1;
use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
use wayland_client::{Proxy, QueueHandle, WEnum};

use crate::config::ValidatedConfig;
use crate::protocol::river_input_management_v1::{
    river_input_device_v1::{self, RiverInputDeviceV1, Type as InputDeviceType},
    river_input_manager_v1::{self, RiverInputManagerV1},
};
use crate::protocol::river_libinput_config_v1::{
    river_libinput_config_v1::{self, RiverLibinputConfigV1},
    river_libinput_device_v1::{self, ClickMethods, RiverLibinputDeviceV1},
    river_libinput_result_v1::{self, RiverLibinputResultV1},
};
use crate::protocol::river_xkb_config_v1::{
    river_xkb_config_v1::{self, KeymapFormat, RiverXkbConfigV1},
    river_xkb_keyboard_v1::{self, RiverXkbKeyboardV1},
    river_xkb_keymap_v1::{self, RiverXkbKeymapV1},
};
use crate::river::{RiverApp, SeatProxyEntry};

const DEFAULT_REPEAT: (i32, i32) = (25, 600);

#[derive(Debug, Default)]
struct Override {
    default: Option<u32>,
    applied: Option<u32>,
}

impl Override {
    fn change<T: TryFrom<u32>>(&mut self, target: Option<u32>) -> Option<T> {
        if target == self.applied {
            return None;
        }
        self.applied = target;
        T::try_from(target.or(self.default)?).ok()
    }
}

#[derive(Debug, Default)]
pub struct InputDeviceEntry {
    pub keyboard: bool,
    pub done: bool,
    pub applied_repeat: Option<(i32, i32)>,
}

#[derive(Default)]
pub struct InputController {
    pub input_manager: Option<RiverInputManagerV1>,
    pub xkb_config: Option<RiverXkbConfigV1>,
    pub libinput_config: Option<RiverLibinputConfigV1>,
    pub devices: HashMap<RiverInputDeviceV1, InputDeviceEntry>,
    pub xkb_keyboards: HashSet<RiverXkbKeyboardV1>,
    pub libinput_devices: HashMap<RiverLibinputDeviceV1, LibinputDeviceEntry>,
    pub active_keymap: Option<(RiverXkbKeymapV1, Option<String>)>,
    pub pending_keymap: Option<(RiverXkbKeymapV1, Option<String>)>,
}

impl InputController {
    pub fn apply_config(
        &mut self,
        cfg: &ValidatedConfig,
        seats: &mut HashMap<RiverSeatV1, SeatProxyEntry>,
        qh: &QueueHandle<RiverApp>,
    ) {
        self.sync_keymap(cfg, qh);
        for (proxy, dev) in &mut self.devices {
            dev.apply_repeat(proxy, cfg);
        }
        for (proxy, dev) in &mut self.libinput_devices {
            dev.apply_touchpad(proxy, cfg, qh);
        }
        for (proxy, seat) in seats {
            if !seat.removed {
                seat.apply_cursor(proxy, cfg);
            }
        }
    }

    fn sync_keymap(&mut self, cfg: &ValidatedConfig, qh: &QueueHandle<RiverApp>) {
        let Some(xkb_cfg) = &self.xkb_config else {
            return;
        };
        let want = cfg.compiled_keymap.as_ref();
        let current = self.pending_keymap.as_ref().or(self.active_keymap.as_ref());
        if current.and_then(|(_, tag)| tag.as_ref()) == want {
            return;
        }
        match keymap_file(cfg) {
            Ok(fd) => {
                let km = xkb_cfg.create_keymap(fd.as_fd(), KeymapFormat::TextV1, qh, ());
                if let Some((old, _)) = self.pending_keymap.replace((km, want.cloned())) {
                    old.destroy();
                }
            }
            Err(e) => tracing::warn!("failed to prepare XKB keymap: {e}"),
        }
    }
}

// Each row pairs the configured option with River's capability, default event, and setter.
macro_rules! touchpad_options {
    ($dev:ident; $( $field:ident, $supported:expr => $event:ident($arg:ident), $set:ident; )*) => {
        #[derive(Default)]
        pub struct LibinputDeviceEntry {
            done: bool,
            tap_supported: bool,
            scroll_supported: bool,
            click_methods: u32,
            $( $field: Override, )*
        }

        impl LibinputDeviceEntry {
            fn apply_touchpad(&mut self, proxy: &RiverLibinputDeviceV1, cfg: &ValidatedConfig, qh: &QueueHandle<RiverApp>) {
                let $dev = self;
                if !$dev.done || (!$dev.tap_supported && $dev.click_methods & 0b11 == 0) {
                    return;
                }
                let desired = &cfg.raw.touchpad;
                $(
                    if $supported && let Some(v) = $dev.$field.change(desired.$field.map(|value| value as u32)) {
                        proxy.$set(v, qh, stringify!($set));
                    }
                )*
            }

            fn update(&mut self, event: river_libinput_device_v1::Event, proxy: &RiverLibinputDeviceV1, cfg: &ValidatedConfig, qh: &QueueHandle<RiverApp>) {
                use river_libinput_device_v1::Event as E;
                match event {
                    $( E::$event { $arg: WEnum::Value(v) } => self.$field.default = Some(v as u32), )*
                    E::TapSupport { finger_count } => self.tap_supported = finger_count > 0,
                    E::NaturalScrollSupport { supported } => self.scroll_supported = supported != 0,
                    E::ClickMethodSupport { methods: WEnum::Value(m) } => self.click_methods = m.bits(),
                    E::Done if !self.done => {
                        self.done = true;
                        self.apply_touchpad(proxy, cfg, qh);
                    }
                    _ => {}
                }
            }
        }
    };
}

touchpad_options! { dev;
    tap, dev.tap_supported => TapDefault(state), set_tap;
    tap_button_map, dev.tap_supported => TapButtonMapDefault(button_map), set_tap_button_map;
    natural_scroll, dev.scroll_supported => NaturalScrollDefault(state), set_natural_scroll;
    click_method, dev.click_methods != 0 => ClickMethodDefault(method), set_click_method;
    clickfinger_button_map, dev.click_methods & ClickMethods::Clickfinger.bits() != 0 =>
        ClickfingerButtonMapDefault(button_map), set_clickfinger_button_map;
}

impl SeatProxyEntry {
    pub(crate) fn apply_cursor(&mut self, proxy: &RiverSeatV1, cfg: &ValidatedConfig) {
        if proxy.version() < 2 {
            return;
        }
        let cursor = &cfg.raw.cursor;
        let want = cursor
            .theme
            .as_ref()
            .map(|theme| (theme.clone(), cursor.size));
        if self.applied_cursor != want {
            proxy.set_xcursor_theme(
                cursor.theme.as_deref().unwrap_or("default").to_owned(),
                cursor.size,
            );
            self.applied_cursor = want;
        }
    }
}

impl InputDeviceEntry {
    fn apply_repeat(&mut self, proxy: &RiverInputDeviceV1, cfg: &ValidatedConfig) {
        if !self.done || !self.keyboard {
            return;
        }
        let kb = &cfg.raw.keyboard;
        let target = (kb.repeat_rate.is_some() || kb.repeat_delay.is_some()).then(|| {
            (
                kb.repeat_rate.unwrap_or(DEFAULT_REPEAT.0),
                kb.repeat_delay.unwrap_or(DEFAULT_REPEAT.1),
            )
        });
        if self.applied_repeat != target {
            let (rate, delay) = target.unwrap_or(DEFAULT_REPEAT);
            proxy.set_repeat_info(rate, delay);
            self.applied_repeat = target;
        }
    }
}

fn keymap_file(cfg: &ValidatedConfig) -> std::io::Result<std::fs::File> {
    let fallback;
    let text = match &cfg.compiled_keymap {
        Some(text) => text,
        None => {
            fallback = cfg
                .raw
                .keyboard
                .compile_keymap()
                .map_err(std::io::Error::other)?;
            &fallback
        }
    };
    let fd = memfd_create(
        c"stile-xkb-keymap",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?;
    let mut file = std::fs::File::from(fd);
    file.write_all(text.as_bytes())?;
    file.write_all(&[0])?;
    file.rewind()?;
    fcntl_add_seals(
        &file,
        SealFlags::SEAL | SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW,
    )?;
    Ok(file)
}

river_dispatch!(RiverInputManagerV1, (), |state, _p, event, _d, _qh| {
    if let river_input_manager_v1::Event::InputDevice { id } = event {
        let done = id.version() < 2;
        state.input_ctl.devices.insert(id, InputDeviceEntry { done, ..Default::default() });
    }
}, children: [
    river_input_manager_v1::EVT_INPUT_DEVICE_OPCODE => (RiverInputDeviceV1, ()),
]);

river_dispatch!(RiverInputDeviceV1, (), |state, proxy, event, _d, _qh| {
    use river_input_device_v1::Event as E;
    if let E::Removed = event {
        state.input_ctl.devices.remove(proxy);
        proxy.destroy();
        return;
    }
    let Some(dev) = state.input_ctl.devices.get_mut(proxy) else {
        return;
    };
    match event {
        E::Type {
            _type: WEnum::Value(t),
        } => dev.keyboard = t == InputDeviceType::Keyboard,
        E::Done => dev.done = true,
        _ => return,
    }
    dev.apply_repeat(proxy, &state.state.config);
});

river_dispatch!(RiverXkbConfigV1, (), |state, _p, event, _d, _qh| {
    if let river_xkb_config_v1::Event::XkbKeyboard { id } = event {
        if let Some((km, _)) = &state.input_ctl.active_keymap {
            id.set_keymap(km);
        }
        state.input_ctl.xkb_keyboards.insert(id);
    }
}, children: [
    river_xkb_config_v1::EVT_XKB_KEYBOARD_OPCODE => (RiverXkbKeyboardV1, ()),
]);

river_dispatch!(RiverXkbKeymapV1, (), |state, proxy, event, _d, _qh| {
    use river_xkb_keymap_v1::Event as E;
    let ctl = &mut state.input_ctl;
    let Some((km, tag)) = ctl.pending_keymap.take_if(|(p, _)| p == proxy) else {
        return;
    };
    match event {
        E::Success => {
            for kb in &ctl.xkb_keyboards {
                kb.set_keymap(&km);
            }
            if let Some((old, _)) = ctl.active_keymap.replace((km, tag)) {
                old.destroy();
            }
        }
        E::Failure { error_msg } => {
            tracing::warn!("River rejected XKB keymap: {error_msg}");
            km.destroy();
        }
    }
});

river_dispatch!(RiverXkbKeyboardV1, (), |state, proxy, event, _d, _qh| {
    if let river_xkb_keyboard_v1::Event::Removed = event {
        state.input_ctl.xkb_keyboards.remove(proxy);
        proxy.destroy();
    }
});

river_dispatch!(RiverLibinputConfigV1, (), |state, _p, event, _d, _qh| {
    if let river_libinput_config_v1::Event::LibinputDevice { id } = event {
        let done = id.version() < 2;
        state.input_ctl.libinput_devices.insert(id, LibinputDeviceEntry {done, ..Default::default()});
    }
}, children: [
    river_libinput_config_v1::EVT_LIBINPUT_DEVICE_OPCODE => (RiverLibinputDeviceV1, ()),
]);

river_dispatch!(RiverLibinputDeviceV1, (), |state, proxy, event, _d, qh| {
    use river_libinput_device_v1::Event as E;
    if let E::Removed = event {
        state.input_ctl.libinput_devices.remove(proxy);
        proxy.destroy();
        return;
    }
    let Some(dev) = state.input_ctl.libinput_devices.get_mut(proxy) else {
        return;
    };
    dev.update(event, proxy, &state.state.config, qh);
});

river_dispatch!(
    RiverLibinputResultV1,
    &'static str,
    |_state, _proxy, event, label, _qh| {
        use river_libinput_result_v1::Event as E;
        match event {
            E::Unsupported => tracing::debug!("libinput setting {label} unsupported on device"),
            E::Invalid => tracing::warn!("libinput setting {label} rejected as invalid"),
            E::Success => {}
        }
    }
);
