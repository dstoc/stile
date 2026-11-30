use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use xkbcommon::xkb;

use crate::command::{Command, OutputConfigPatch};

pub const CONFIG_VERSION: u32 = 1;

pub const MOD_SHIFT: u32 = 1;
pub const MOD_CTRL: u32 = 4;
pub const MOD_MOD1: u32 = 8;
pub const MOD_MOD3: u32 = 32;
pub const MOD_MOD4: u32 = 64;
pub const MOD_MOD5: u32 = 128;

pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    #[serde(rename = "mod", default = "default_mod")]
    pub mod_key: String,
    #[serde(default)]
    pub keyboard: KeyboardConfig,
    #[serde(default)]
    pub mouse: MouseConfig,
    #[serde(default)]
    pub cursor: CursorConfig,
    #[serde(default)]
    pub touchpad: TouchpadConfig,
    #[serde(default)]
    pub session: SessionConfig,
    #[serde(default)]
    pub bindings: BindingsConfig,
    #[serde(default)]
    pub window_rules: Vec<WindowRule>,
    #[serde(default)]
    pub outputs: Vec<OutputConfigPatch>,
}

fn default_mod() -> String {
    "Super".to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct KeyboardConfig {
    pub warp: bool,
    pub xkb_rules: Option<String>,
    pub xkb_model: Option<String>,
    pub xkb_layout: Option<String>,
    pub xkb_variant: Option<String>,
    pub xkb_options: Option<String>,
    pub repeat_rate: Option<i32>,
    pub repeat_delay: Option<i32>,
}

impl Default for KeyboardConfig {
    fn default() -> Self {
        Self {
            warp: true,
            xkb_rules: None,
            xkb_model: None,
            xkb_layout: None,
            xkb_variant: None,
            xkb_options: None,
            repeat_rate: None,
            repeat_delay: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MouseConfig {
    pub focus_follows_mouse: bool,
    pub r#move: String,
    pub resize: String,
}

impl Default for MouseConfig {
    fn default() -> Self {
        Self {
            focus_follows_mouse: true,
            r#move: "Mod+LeftButton".to_owned(),
            resize: "Mod+RightButton".to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CursorConfig {
    pub theme: Option<String>,
    pub size: u32,
    pub warp_on_new_window: bool,
}

impl Default for CursorConfig {
    fn default() -> Self {
        Self {
            theme: None,
            size: 24,
            warp_on_new_window: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TapButtonMap {
    Lrm,
    Lmr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClickMethod {
    None,
    ButtonAreas,
    Clickfinger,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TouchpadConfig {
    pub tap: Option<bool>,
    pub natural_scroll: Option<bool>,
    pub tap_button_map: Option<TapButtonMap>,
    pub click_method: Option<ClickMethod>,
    pub clickfinger_button_map: Option<TapButtonMap>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionConfig {
    pub exec: Vec<Vec<String>>,
    pub exec_always: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindingSpec<W = Option<bool>> {
    pub command: Command,
    #[serde(default)]
    pub warp: W,
    #[serde(default)]
    pub repeat: bool,
    #[serde(default)]
    pub cleanup: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BindingsConfig {
    pub press: BTreeMap<String, BindingSpec>,
    pub release: BTreeMap<String, BindingSpec>,
    pub passthrough_chord: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowRule {
    pub app_id: String,
    pub floating: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyChord {
    pub modifiers: u32,
    pub keysym: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PointerChord {
    pub modifiers: u32,
    pub button: u32,
}

pub type ResolvedKeyBinding = BindingSpec<bool>;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChordBindings {
    pub press: Option<ResolvedKeyBinding>,
    pub release: Option<ResolvedKeyBinding>,
    pub passthrough: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedConfig {
    pub raw: Config,
    pub mod_mask: u32,
    pub bindings: BTreeMap<KeyChord, ChordBindings>,
    pub move_binding: PointerChord,
    pub resize_binding: PointerChord,
    pub compiled_keymap: Option<String>,
}

impl Default for ValidatedConfig {
    fn default() -> Self {
        parse_and_validate("version = 1\n").expect("minimal default config must validate")
    }
}

pub fn resolve_config_path(override_path: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = override_path {
        return Ok(p.to_path_buf());
    }
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Ok(PathBuf::from(xdg).join("stile/config.toml"));
    }
    let home = env::var("HOME").map_err(|_| "neither XDG_CONFIG_HOME nor HOME is set")?;
    Ok(PathBuf::from(home).join(".config/stile/config.toml"))
}

pub fn load_and_validate(path: &Path) -> Result<ValidatedConfig, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read config {}: {e}", path.display()))?;
    parse_and_validate(&text)
}

pub fn parse_and_validate(toml_str: &str) -> Result<ValidatedConfig, String> {
    let raw: Config = toml::from_str(toml_str).map_err(|e| format!("config parse error: {e}"))?;
    validate_config(raw)
}

pub fn validate_config(raw: Config) -> Result<ValidatedConfig, String> {
    if raw.version != CONFIG_VERSION {
        return Err(format!(
            "unsupported config version {} (expected {})",
            raw.version, CONFIG_VERSION
        ));
    }

    let primary = raw.mod_key.trim().to_ascii_lowercase();
    let mod_mask = primary_bit(&primary).ok_or_else(|| {
        format!("invalid primary mod '{primary}' (expected Super/Mod4, Alt/Mod1, Mod3, or Mod5)")
    })?;

    for (name, value) in [
        ("repeat_rate", raw.keyboard.repeat_rate),
        ("repeat_delay", raw.keyboard.repeat_delay),
    ] {
        if value.is_some_and(|v| v < 0) {
            return Err(format!("keyboard.{name} must be >= 0"));
        }
    }
    if raw.cursor.size == 0 {
        return Err("cursor.size must be > 0".into());
    }

    for (name, commands) in [
        ("exec", &raw.session.exec),
        ("exec_always", &raw.session.exec_always),
    ] {
        for (i, argv) in commands.iter().enumerate() {
            if argv.first().is_none_or(String::is_empty) {
                return Err(format!(
                    "session.{name}[{i}] must contain a non-empty program argv[0]"
                ));
            }
        }
    }
    for (idx, rule) in raw.window_rules.iter().enumerate() {
        if rule.app_id.trim().is_empty() {
            return Err(format!("window_rules[{idx}].app_id must not be empty"));
        }
    }

    validate_output_patches(&raw.outputs)?;

    let move_binding = parse_pointer_chord(&raw.mouse.r#move, mod_mask)
        .map_err(|e| format!("mouse.move '{}': {e}", raw.mouse.r#move))?;
    let resize_binding = parse_pointer_chord(&raw.mouse.resize, mod_mask)
        .map_err(|e| format!("mouse.resize '{}': {e}", raw.mouse.resize))?;
    if move_binding == resize_binding {
        return Err("mouse.move and mouse.resize must not share the same chord".into());
    }

    let bindings = resolve_bindings(&raw.bindings, mod_mask, raw.keyboard.warp)?;
    let compiled_keymap = raw.keyboard.custom_keymap()?;

    Ok(ValidatedConfig {
        raw,
        mod_mask,
        bindings,
        move_binding,
        resize_binding,
        compiled_keymap,
    })
}

fn resolve_bindings(
    raw: &BindingsConfig,
    mod_mask: u32,
    keyboard_warp: bool,
) -> Result<BTreeMap<KeyChord, ChordBindings>, String> {
    let mut bindings = BTreeMap::<KeyChord, ChordBindings>::new();
    for (press, table) in [(true, &raw.press), (false, &raw.release)] {
        let kind = if press { "press" } else { "release" };
        for (name, spec) in table {
            let error = |msg: &str| format!("bindings.{kind}['{name}']: {msg}");
            if press && spec.cleanup {
                return Err(error("cleanup = true is only valid on release bindings"));
            }
            if !press && spec.repeat {
                return Err(error("repeat = true is not valid on release bindings"));
            }
            spec.command
                .validates_non_empty_argv()
                .map_err(|e| error(&e))?;
            let chord = parse_key_chord(name, mod_mask).map_err(|e| error(&e))?;
            let binding = bindings.entry(chord).or_default();
            if spec.cleanup && binding.press.is_none() {
                return Err(error("cleanup = true requires a paired press binding"));
            }
            let slot = if press {
                &mut binding.press
            } else {
                &mut binding.release
            };
            if slot.is_some() {
                return Err(format!(
                    "duplicate normalized {kind} binding chord '{name}'"
                ));
            }
            *slot = Some(ResolvedKeyBinding {
                command: spec.command.clone(),
                warp: spec
                    .warp
                    .unwrap_or_else(|| keyboard_warp && spec.command.default_keyboard_warp()),
                repeat: spec.repeat,
                cleanup: spec.cleanup,
            });
            if press
                && raw.passthrough_chord.is_none()
                && matches!(spec.command, Command::BindingsPassthrough { .. })
            {
                binding.passthrough = true;
            }
        }
    }
    let recovery = raw
        .passthrough_chord
        .as_deref()
        .or_else(|| (!bindings.values().any(|b| b.passthrough)).then_some("Mod+Shift+Escape"));
    if let Some(name) = recovery {
        let chord = parse_key_chord(name, mod_mask)
            .map_err(|e| format!("bindings.passthrough_chord '{name}': {e}"))?;
        bindings.entry(chord).or_default().passthrough = true;
    }
    Ok(bindings)
}

pub(crate) fn validate_output_patches(outputs: &[OutputConfigPatch]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for out in outputs {
        if out.name.trim().is_empty() {
            return Err("output configuration name must not be empty".into());
        }
        if !seen.insert(out.name.as_str()) {
            return Err(format!(
                "duplicate output name '{}' in [[outputs]]",
                out.name
            ));
        }
        if let Some(scale) = out.scale
            && (!scale.is_finite() || scale <= 0.0)
        {
            return Err(format!(
                "output '{}' scale must be finite and > 0",
                out.name
            ));
        }
        if let Some(mode) = &out.mode
            && (mode.width <= 0 || mode.height <= 0 || mode.refresh_mhz <= 0)
        {
            return Err(format!(
                "output '{}' mode width, height, and refresh_mhz must be > 0",
                out.name
            ));
        }
    }
    Ok(())
}

fn primary_bit(name: &str) -> Option<u32> {
    match name {
        "super" | "logo" | "mod4" => Some(MOD_MOD4),
        "alt" | "mod1" => Some(MOD_MOD1),
        "mod3" => Some(MOD_MOD3),
        "mod5" => Some(MOD_MOD5),
        _ => None,
    }
}

fn split_chord(raw: &str, mod_mask: u32) -> Result<(u32, &str), String> {
    let mut parts = raw.split('+').map(str::trim);
    let key = parts.next_back().unwrap_or_default();
    if key.is_empty() || parts.clone().any(str::is_empty) {
        return Err("empty chord component".into());
    }
    let mut mask = 0;
    for part in parts {
        let bit = match part.to_ascii_lowercase().as_str() {
            "mod" => mod_mask,
            "shift" => MOD_SHIFT,
            "ctrl" | "control" => MOD_CTRL,
            other => primary_bit(other).ok_or_else(|| format!("unknown modifier '{other}'"))?,
        };
        if mask & bit != 0 {
            return Err(format!("duplicate modifier '{part}' in chord"));
        }
        mask |= bit;
    }
    Ok((mask, key))
}

pub fn parse_key_chord(raw: &str, mod_mask: u32) -> Result<KeyChord, String> {
    let (modifiers, key_part) = split_chord(raw, mod_mask)?;
    Ok(KeyChord {
        modifiers,
        keysym: resolve_keysym(key_part)?,
    })
}

pub fn resolve_keysym(name: &str) -> Result<u32, String> {
    let sym = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS);
    if sym.raw() != 0 {
        return Ok(sym.raw());
    }
    // Multi-character names like "Space" in config map cleanly via case-insensitive fallback,
    // while single-character keysyms remain case-sensitive ("h" vs "H").
    if name.len() > 1 {
        let ci = xkb::keysym_from_name(name, xkb::KEYSYM_CASE_INSENSITIVE);
        if ci.raw() != 0 {
            return Ok(ci.raw());
        }
    }
    Err(format!("unknown XKB keysym '{name}'"))
}

pub fn parse_pointer_chord(raw: &str, mod_mask: u32) -> Result<PointerChord, String> {
    let (modifiers, btn_part) = split_chord(raw, mod_mask)?;
    let button = match btn_part.to_ascii_lowercase().as_str() {
        "leftbutton" | "buttonleft" | "btn_left" | "left" => BTN_LEFT,
        "rightbutton" | "buttonright" | "btn_right" | "right" => BTN_RIGHT,
        "middlebutton" | "buttonmiddle" | "btn_middle" | "middle" => BTN_MIDDLE,
        other => return Err(format!("unknown pointer button '{other}'")),
    };
    Ok(PointerChord { modifiers, button })
}

impl KeyboardConfig {
    fn custom_keymap(&self) -> Result<Option<String>, String> {
        let any_xkb = self.xkb_rules.is_some()
            || self.xkb_model.is_some()
            || self.xkb_layout.is_some()
            || self.xkb_variant.is_some()
            || self.xkb_options.is_some();
        any_xkb.then(|| self.compile_keymap()).transpose()
    }

    pub(crate) fn compile_keymap(&self) -> Result<String, String> {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap = xkb::Keymap::new_from_names(
        &ctx,
        self.xkb_rules.as_deref().unwrap_or(""),
        self.xkb_model.as_deref().unwrap_or(""),
        self.xkb_layout.as_deref().unwrap_or(""),
        self.xkb_variant.as_deref().unwrap_or(""),
        self.xkb_options.clone(),
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .ok_or_else(|| {
        "failed to compile XKB keymap (verify xkb rules/model/layout/variant/options exist on host)"
            .to_owned()
    })?;

        Ok(keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1))
    }
}
