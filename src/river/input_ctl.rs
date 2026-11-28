use std::collections::HashMap;
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsFd;

use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
use wayland_client::backend::ObjectId;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use xkbcommon::xkb;

use crate::config::{ClickMethod as CfgClickMethod, TapButtonMap as CfgButtonMap, ValidatedConfig};
use crate::protocol::river_input_management_v1::{
    river_input_device_v1::{self, RiverInputDeviceV1, Type as InputDeviceType},
    river_input_manager_v1::{self, RiverInputManagerV1},
};
use crate::protocol::river_libinput_config_v1::{
    river_libinput_config_v1::{self, RiverLibinputConfigV1},
    river_libinput_device_v1::{
        self, ClickMethod, ClickMethods, ClickfingerButtonMap, NaturalScrollState,
        RiverLibinputDeviceV1, TapButtonMap, TapState,
    },
    river_libinput_result_v1::{self, RiverLibinputResultV1},
};
use crate::protocol::river_window_management_v1::river_seat_v1::RiverSeatV1;
use crate::protocol::river_xkb_config_v1::{
    river_xkb_config_v1::{self, KeymapFormat, RiverXkbConfigV1},
    river_xkb_keyboard_v1::{self, RiverXkbKeyboardV1},
    river_xkb_keymap_v1::{self, RiverXkbKeymapV1},
};
use crate::river::{RiverApp, SeatProxyEntry};

const DEFAULT_REPEAT_RATE: i32 = 25;
const DEFAULT_REPEAT_DELAY: i32 = 600;

const P_TAP: usize = 0;
const P_TAP_MAP: usize = 1;
const P_NAT_SCROLL: usize = 2;
const P_CLICK_METHOD: usize = 3;
const P_CLICKFINGER_MAP: usize = 4;

#[derive(Debug)]
pub struct InputDeviceEntry {
    pub proxy: RiverInputDeviceV1,
    pub dev_type: Option<InputDeviceType>,
    pub done: bool,
    pub applied_repeat: Option<(i32, i32)>,
}

#[derive(Debug)]
pub struct LibinputDeviceEntry {
    pub proxy: RiverLibinputDeviceV1,
    pub done: bool,
    pub tap_finger_count: i32,
    pub natural_scroll_supported: bool,
    pub click_methods_supported: u32,
    pub props: [(Option<u32>, Option<u32>); 5],
}

impl LibinputDeviceEntry {
    fn new(proxy: RiverLibinputDeviceV1) -> Self {
        Self {
            done: proxy.version() < 2,
            proxy,
            tap_finger_count: 0,
            natural_scroll_supported: false,
            click_methods_supported: 0,
            props: [(None, None); 5],
        }
    }

    fn is_touchpad(&self) -> bool {
        self.tap_finger_count > 0 || (self.click_methods_supported & 0b11) != 0
    }
}

#[derive(Default)]
pub struct InputController {
    pub input_manager: Option<RiverInputManagerV1>,
    pub xkb_config: Option<RiverXkbConfigV1>,
    pub libinput_config: Option<RiverLibinputConfigV1>,
    pub devices: HashMap<ObjectId, InputDeviceEntry>,
    pub xkb_keyboards: HashMap<ObjectId, RiverXkbKeyboardV1>,
    pub libinput_devices: HashMap<ObjectId, LibinputDeviceEntry>,
    pub active_keymap: Option<(RiverXkbKeymapV1, Option<String>)>,
    pub pending_keymap: Option<(RiverXkbKeymapV1, Option<String>)>,
    pub pending_results: HashMap<ObjectId, &'static str>,
    pub cursor_applied: HashMap<ObjectId, (String, u32)>,
}

impl InputController {
    pub fn apply_config(
        &mut self,
        cfg: &ValidatedConfig,
        seats: &HashMap<ObjectId, SeatProxyEntry>,
        qh: &QueueHandle<RiverApp>,
    ) {
        self.sync_keymap(cfg, qh);
        let repeat = desired_repeat(cfg);
        for dev in self.devices.values_mut() {
            apply_device_repeat(dev, repeat);
        }
        let ids: Vec<ObjectId> = self.libinput_devices.keys().cloned().collect();
        for id in ids {
            self.apply_touchpad_by_id(&id, cfg, qh);
        }
        for seat in seats.values() {
            if !seat.removed {
                self.apply_cursor_to_seat(&seat.proxy, cfg);
            }
        }
    }

    pub fn apply_cursor_to_seat(&mut self, seat: &RiverSeatV1, cfg: &ValidatedConfig) {
        if seat.version() < 2 {
            return;
        }
        let sid = seat.id();
        let want = cfg
            .raw
            .cursor
            .theme
            .as_ref()
            .map(|t| (t.clone(), cfg.raw.cursor.size));
        match want {
            Some(pair) if self.cursor_applied.get(&sid) != Some(&pair) => {
                seat.set_xcursor_theme(pair.0.clone(), pair.1);
                self.cursor_applied.insert(sid, pair);
            }
            None if self.cursor_applied.contains_key(&sid) => {
                seat.set_xcursor_theme("default".to_owned(), cfg.raw.cursor.size);
                self.cursor_applied.remove(&sid);
            }
            _ => {}
        }
    }

    fn sync_keymap(&mut self, cfg: &ValidatedConfig, qh: &QueueHandle<RiverApp>) {
        let Some(xkb_cfg) = &self.xkb_config else {
            return;
        };
        let want = cfg.compiled_keymap.as_ref();
        let unchanged = match (&self.pending_keymap, &self.active_keymap, want) {
            (Some((_, s)), _, Some(w)) | (None, Some((_, s)), Some(w)) => {
                s.as_deref() == Some(w.as_str())
            }
            (None, None, None) | (Some((_, None)), _, None) => true,
            _ => false,
        };
        if unchanged {
            return;
        }
        let (text, tag) = match want {
            Some(t) => (t.clone(), Some(t.clone())),
            None => {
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
                (km.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1), None)
            }
        };
        match create_sealed_keymap_fd(&text) {
            Ok(fd) => {
                let km = xkb_cfg.create_keymap(fd.as_fd(), KeymapFormat::TextV1, qh, ());
                if let Some((old, _)) = self.pending_keymap.replace((km, tag)) {
                    old.destroy();
                }
            }
            Err(e) => tracing::warn!("failed to create keymap memfd: {e}"),
        }
    }

    fn apply_touchpad_by_id(
        &mut self,
        id: &ObjectId,
        cfg: &ValidatedConfig,
        qh: &QueueHandle<RiverApp>,
    ) {
        let Some(dev) = self.libinput_devices.get_mut(id) else {
            return;
        };
        if !dev.done || !dev.is_touchpad() {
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
        let cf_supported = (dev.click_methods_supported & ClickMethods::Clickfinger.bits()) != 0;
        let targets = [
            (dev.tap_finger_count > 0, tp.tap.map(u32::from), "set_tap"),
            (
                dev.tap_finger_count > 0,
                tp.tap_button_map.map(bmap),
                "set_tap_button_map",
            ),
            (
                dev.natural_scroll_supported,
                tp.natural_scroll.map(u32::from),
                "set_natural_scroll",
            ),
            (
                dev.click_methods_supported != 0,
                tp.click_method.map(cmethod),
                "set_click_method",
            ),
            (
                cf_supported,
                tp.clickfinger_button_map.map(bmap),
                "set_clickfinger_button_map",
            ),
        ];
        for (idx, (supported, want, label)) in targets.into_iter().enumerate() {
            if !supported {
                continue;
            }
            let (def, applied) = &mut dev.props[idx];
            let send = match want {
                Some(v) if *applied != Some(v) => {
                    *applied = Some(v);
                    Some(v)
                }
                None if applied.is_some() => {
                    *applied = None;
                    *def
                }
                _ => None,
            };
            if let Some(val) = send
                && let Some(res) = send_libinput_prop(&dev.proxy, idx, val, qh)
            {
                self.pending_results.insert(res.id(), label);
            }
        }
    }
}

fn send_libinput_prop(
    px: &RiverLibinputDeviceV1,
    idx: usize,
    val: u32,
    qh: &QueueHandle<RiverApp>,
) -> Option<RiverLibinputResultV1> {
    Some(match idx {
        P_TAP => px.set_tap(TapState::try_from(val).ok()?, qh, ()),
        P_TAP_MAP => px.set_tap_button_map(TapButtonMap::try_from(val).ok()?, qh, ()),
        P_NAT_SCROLL => px.set_natural_scroll(NaturalScrollState::try_from(val).ok()?, qh, ()),
        P_CLICK_METHOD => px.set_click_method(ClickMethod::try_from(val).ok()?, qh, ()),
        _ => px.set_clickfinger_button_map(ClickfingerButtonMap::try_from(val).ok()?, qh, ()),
    })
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

fn apply_device_repeat(dev: &mut InputDeviceEntry, target: Option<(i32, i32)>) {
    if !dev.done || dev.dev_type != Some(InputDeviceType::Keyboard) {
        return;
    }
    match target {
        Some((r, d)) if dev.applied_repeat != Some((r, d)) => {
            dev.proxy.set_repeat_info(r, d);
            dev.applied_repeat = Some((r, d));
        }
        None if dev.applied_repeat.is_some() => {
            dev.proxy
                .set_repeat_info(DEFAULT_REPEAT_RATE, DEFAULT_REPEAT_DELAY);
            dev.applied_repeat = None;
        }
        _ => {}
    }
}

fn create_sealed_keymap_fd(keymap_text: &str) -> Result<std::fs::File, String> {
    let fd = memfd_create(
        c"stile-xkb-keymap",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )
    .map_err(|e| format!("memfd_create failed: {e}"))?;
    let mut file = std::fs::File::from(fd);
    file.write_all(keymap_text.as_bytes())
        .and_then(|()| file.write_all(&[0]))
        .and_then(|()| file.seek(SeekFrom::Start(0)))
        .map_err(|e| format!("failed to write keymap memfd: {e}"))?;
    fcntl_add_seals(
        &file,
        SealFlags::SEAL | SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW,
    )
    .map_err(|e| format!("failed to seal keymap memfd: {e}"))?;
    Ok(file)
}

impl Dispatch<RiverInputManagerV1, ()> for RiverApp {
    fn event(
        state: &mut Self,
        _p: &RiverInputManagerV1,
        event: river_input_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let river_input_manager_v1::Event::InputDevice { id } = event {
            state.input_ctl.devices.insert(
                id.id(),
                InputDeviceEntry {
                    done: id.version() < 2,
                    proxy: id,
                    dev_type: None,
                    applied_repeat: None,
                },
            );
        }
    }
    wayland_client::event_created_child!(RiverApp, RiverInputManagerV1, [
        river_input_manager_v1::EVT_INPUT_DEVICE_OPCODE => (RiverInputDeviceV1, ()),
    ]);
}

impl Dispatch<RiverInputDeviceV1, ()> for RiverApp {
    fn event(
        state: &mut Self,
        proxy: &RiverInputDeviceV1,
        event: river_input_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use river_input_device_v1::Event as E;
        let oid = proxy.id();
        match event {
            E::Removed => {
                state.input_ctl.devices.remove(&oid);
                proxy.destroy();
            }
            E::Type {
                _type: WEnum::Value(t),
            } => {
                if let Some(dev) = state.input_ctl.devices.get_mut(&oid) {
                    dev.dev_type = Some(t);
                    if dev.done {
                        apply_device_repeat(dev, desired_repeat(&state.state.config));
                    }
                }
            }
            E::Done => {
                if let Some(dev) = state.input_ctl.devices.get_mut(&oid) {
                    dev.done = true;
                    apply_device_repeat(dev, desired_repeat(&state.state.config));
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<RiverXkbConfigV1, ()> for RiverApp {
    fn event(
        state: &mut Self,
        _p: &RiverXkbConfigV1,
        event: river_xkb_config_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let river_xkb_config_v1::Event::XkbKeyboard { id } = event {
            if let Some((km, _)) = &state.input_ctl.active_keymap {
                id.set_keymap(km);
            }
            state.input_ctl.xkb_keyboards.insert(id.id(), id);
        }
    }
    wayland_client::event_created_child!(RiverApp, RiverXkbConfigV1, [
        river_xkb_config_v1::EVT_XKB_KEYBOARD_OPCODE => (RiverXkbKeyboardV1, ()),
    ]);
}

impl Dispatch<RiverXkbKeymapV1, ()> for RiverApp {
    fn event(
        state: &mut Self,
        proxy: &RiverXkbKeymapV1,
        event: river_xkb_keymap_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use river_xkb_keymap_v1::Event as E;
        let matches = state
            .input_ctl
            .pending_keymap
            .as_ref()
            .is_some_and(|(p, _)| p.id() == proxy.id());
        match event {
            E::Success => {
                if matches && let Some((km, tag)) = state.input_ctl.pending_keymap.take() {
                    for kb in state.input_ctl.xkb_keyboards.values() {
                        kb.set_keymap(&km);
                    }
                    if let Some((old, _)) = state.input_ctl.active_keymap.replace((km, tag)) {
                        old.destroy();
                    }
                } else {
                    proxy.destroy();
                }
            }
            E::Failure { error_msg } => {
                tracing::warn!("River rejected XKB keymap: {error_msg}");
                if matches {
                    state.input_ctl.pending_keymap = None;
                }
                proxy.destroy();
            }
        }
    }
}

impl Dispatch<RiverXkbKeyboardV1, ()> for RiverApp {
    fn event(
        state: &mut Self,
        proxy: &RiverXkbKeyboardV1,
        event: river_xkb_keyboard_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let river_xkb_keyboard_v1::Event::Removed = event {
            state.input_ctl.xkb_keyboards.remove(&proxy.id());
            proxy.destroy();
        }
    }
}

impl Dispatch<RiverLibinputConfigV1, ()> for RiverApp {
    fn event(
        state: &mut Self,
        _p: &RiverLibinputConfigV1,
        event: river_libinput_config_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let river_libinput_config_v1::Event::LibinputDevice { id } = event {
            let oid = id.id();
            let entry = LibinputDeviceEntry::new(id);
            let done = entry.done;
            state.input_ctl.libinput_devices.insert(oid.clone(), entry);
            if done {
                let cfg = state.state.config.clone();
                state.input_ctl.apply_touchpad_by_id(&oid, &cfg, qh);
            }
        }
    }
    wayland_client::event_created_child!(RiverApp, RiverLibinputConfigV1, [
        river_libinput_config_v1::EVT_LIBINPUT_DEVICE_OPCODE => (RiverLibinputDeviceV1, ()),
    ]);
}

impl Dispatch<RiverLibinputDeviceV1, ()> for RiverApp {
    fn event(
        state: &mut Self,
        proxy: &RiverLibinputDeviceV1,
        event: river_libinput_device_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        use river_libinput_device_v1::Event as E;
        let oid = proxy.id();
        if let E::Removed = event {
            state.input_ctl.libinput_devices.remove(&oid);
            proxy.destroy();
            return;
        }
        let Some(dev) = state.input_ctl.libinput_devices.get_mut(&oid) else {
            return;
        };
        match event {
            E::TapSupport { finger_count } => dev.tap_finger_count = finger_count,
            E::TapDefault {
                state: WEnum::Value(s),
            } => dev.props[P_TAP].0 = Some(s as u32),
            E::TapButtonMapDefault {
                button_map: WEnum::Value(m),
            } => dev.props[P_TAP_MAP].0 = Some(m as u32),
            E::NaturalScrollSupport { supported } => dev.natural_scroll_supported = supported != 0,
            E::NaturalScrollDefault {
                state: WEnum::Value(s),
            } => dev.props[P_NAT_SCROLL].0 = Some(s as u32),
            E::ClickMethodSupport {
                methods: WEnum::Value(m),
            } => dev.click_methods_supported = m.bits(),
            E::ClickMethodDefault {
                method: WEnum::Value(m),
            } => dev.props[P_CLICK_METHOD].0 = Some(m as u32),
            E::ClickfingerButtonMapDefault {
                button_map: WEnum::Value(m),
            } => dev.props[P_CLICKFINGER_MAP].0 = Some(m as u32),
            E::Done => {
                let first_done = !dev.done;
                dev.done = true;
                if first_done {
                    let cfg = state.state.config.clone();
                    state.input_ctl.apply_touchpad_by_id(&oid, &cfg, qh);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<RiverLibinputResultV1, ()> for RiverApp {
    fn event(
        state: &mut Self,
        proxy: &RiverLibinputResultV1,
        event: river_libinput_result_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use river_libinput_result_v1::Event as E;
        let label = state
            .input_ctl
            .pending_results
            .remove(&proxy.id())
            .unwrap_or("libinput");
        match event {
            E::Unsupported => tracing::debug!("libinput setting {label} unsupported on device"),
            E::Invalid => tracing::warn!("libinput setting {label} rejected as invalid"),
            E::Success => {}
        }
    }
}
