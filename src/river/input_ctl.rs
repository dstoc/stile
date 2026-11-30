use std::collections::{HashMap, HashSet};
use std::io::{Seek, Write};
use std::os::fd::AsFd;

use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
use wayland_client::backend::ObjectId;
use wayland_client::{Proxy, QueueHandle, WEnum};
use xkbcommon::xkb;

use crate::config::{ClickMethod as CfgClickMethod, TapButtonMap as CfgButtonMap, ValidatedConfig};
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

const DEFAULT_REPEAT_RATE: i32 = 25;
const DEFAULT_REPEAT_DELAY: i32 = 600;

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

#[derive(Debug)]
pub struct InputDeviceEntry {
    pub dev_type: Option<InputDeviceType>,
    pub done: bool,
    pub applied_repeat: Option<(i32, i32)>,
}

#[derive(Debug, Default)]
pub struct LibinputDeviceEntry {
    pub done: bool,
    pub tap_finger_count: i32,
    pub natural_scroll_supported: bool,
    pub click_methods_supported: u32,
    tap: Override,
    tap_map: Override,
    scroll: Override,
    click: Override,
    click_map: Override,
}

impl LibinputDeviceEntry {
    fn is_touchpad(&self) -> bool {
        self.tap_finger_count > 0 || (self.click_methods_supported & 0b11) != 0
    }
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
        seats: &mut HashMap<ObjectId, SeatProxyEntry>,
        qh: &QueueHandle<RiverApp>,
    ) {
        self.sync_keymap(cfg, qh);
        let repeat = desired_repeat(cfg);
        for (proxy, dev) in &mut self.devices {
            apply_device_repeat(proxy, dev, repeat);
        }
        for (proxy, dev) in &mut self.libinput_devices {
            dev.apply_touchpad(proxy, cfg, qh);
        }
        for seat in seats.values_mut() {
            if !seat.removed {
                seat.apply_cursor(cfg);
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
        let default_text;
        let text = if let Some(text) = want {
            text
        } else {
            let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
            let Some(km) = xkb::Keymap::new_from_names(
                &ctx,
                "",
                "",
                "",
                "",
                None,
                xkb::KEYMAP_COMPILE_NO_FLAGS,
            ) else {
                tracing::warn!("failed to compile default XKB keymap on reload");
                return;
            };
            default_text = km.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
            &default_text
        };
        match create_sealed_keymap_fd(text) {
            Ok(fd) => {
                let km = xkb_cfg.create_keymap(fd.as_fd(), KeymapFormat::TextV1, qh, ());
                if let Some((old, _)) = self.pending_keymap.replace((km, want.cloned())) {
                    old.destroy();
                }
            }
            Err(e) => tracing::warn!("failed to create keymap memfd: {e}"),
        }
    }
}

impl LibinputDeviceEntry {
    fn apply_touchpad(
        &mut self,
        proxy: &RiverLibinputDeviceV1,
        cfg: &ValidatedConfig,
        qh: &QueueHandle<RiverApp>,
    ) {
        if !self.done || !self.is_touchpad() {
            return;
        }
        let tp = &cfg.raw.touchpad;
        let bmap = |m| match m {
            CfgButtonMap::Lrm => 0,
            CfgButtonMap::Lmr => 1,
        };
        let cmethod = |m| match m {
            CfgClickMethod::None => 0,
            CfgClickMethod::ButtonAreas => 1,
            CfgClickMethod::Clickfinger => 2,
        };
        if self.tap_finger_count > 0 {
            if let Some(v) = self.tap.change(tp.tap.map(u32::from)) {
                proxy.set_tap(v, qh, "set_tap");
            }
            if let Some(v) = self.tap_map.change(tp.tap_button_map.map(bmap)) {
                proxy.set_tap_button_map(v, qh, "set_tap_button_map");
            }
        }
        if self.natural_scroll_supported
            && let Some(v) = self.scroll.change(tp.natural_scroll.map(u32::from))
        {
            proxy.set_natural_scroll(v, qh, "set_natural_scroll");
        }
        if self.click_methods_supported != 0
            && let Some(v) = self.click.change(tp.click_method.map(cmethod))
        {
            proxy.set_click_method(v, qh, "set_click_method");
        }
        if self.click_methods_supported & ClickMethods::Clickfinger.bits() != 0
            && let Some(v) = self.click_map.change(tp.clickfinger_button_map.map(bmap))
        {
            proxy.set_clickfinger_button_map(v, qh, "set_clickfinger_button_map");
        }
    }
}

impl SeatProxyEntry {
    pub(crate) fn apply_cursor(&mut self, cfg: &ValidatedConfig) {
        if self.proxy.version() < 2 {
            return;
        }
        let cursor = &cfg.raw.cursor;
        let want = cursor
            .theme
            .as_ref()
            .map(|theme| (theme.clone(), cursor.size));
        if self.applied_cursor != want {
            self.proxy.set_xcursor_theme(
                cursor.theme.as_deref().unwrap_or("default").to_owned(),
                cursor.size,
            );
            self.applied_cursor = want;
        }
    }
}

fn desired_repeat(cfg: &ValidatedConfig) -> Option<(i32, i32)> {
    let kb = &cfg.raw.keyboard;
    (kb.repeat_rate.is_some() || kb.repeat_delay.is_some()).then(|| {
        (
            kb.repeat_rate.unwrap_or(DEFAULT_REPEAT_RATE),
            kb.repeat_delay.unwrap_or(DEFAULT_REPEAT_DELAY),
        )
    })
}

fn apply_device_repeat(
    proxy: &RiverInputDeviceV1,
    dev: &mut InputDeviceEntry,
    target: Option<(i32, i32)>,
) {
    if !dev.done || dev.dev_type != Some(InputDeviceType::Keyboard) {
        return;
    }
    if dev.applied_repeat != target {
        let (rate, delay) = target.unwrap_or((DEFAULT_REPEAT_RATE, DEFAULT_REPEAT_DELAY));
        proxy.set_repeat_info(rate, delay);
        dev.applied_repeat = target;
    }
}

fn create_sealed_keymap_fd(keymap_text: &str) -> std::io::Result<std::fs::File> {
    let fd = memfd_create(
        c"stile-xkb-keymap",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?;
    let mut file = std::fs::File::from(fd);
    file.write_all(keymap_text.as_bytes())?;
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
        state.input_ctl.devices.insert(id, InputDeviceEntry { done, dev_type: None, applied_repeat: None });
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
        } => dev.dev_type = Some(t),
        E::Done => dev.done = true,
        _ => return,
    }
    apply_device_repeat(proxy, dev, desired_repeat(&state.state.config));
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
    match event {
        E::TapSupport { finger_count } => dev.tap_finger_count = finger_count,
        E::TapDefault {
            state: WEnum::Value(s),
        } => dev.tap.default = Some(s as u32),
        E::TapButtonMapDefault {
            button_map: WEnum::Value(m),
        } => dev.tap_map.default = Some(m as u32),
        E::NaturalScrollSupport { supported } => dev.natural_scroll_supported = supported != 0,
        E::NaturalScrollDefault {
            state: WEnum::Value(s),
        } => dev.scroll.default = Some(s as u32),
        E::ClickMethodSupport {
            methods: WEnum::Value(m),
        } => dev.click_methods_supported = m.bits(),
        E::ClickMethodDefault {
            method: WEnum::Value(m),
        } => dev.click.default = Some(m as u32),
        E::ClickfingerButtonMapDefault {
            button_map: WEnum::Value(m),
        } => dev.click_map.default = Some(m as u32),
        E::Done if !dev.done => {
            dev.done = true;
            dev.apply_touchpad(proxy, &state.state.config, qh);
        }
        _ => {}
    }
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
