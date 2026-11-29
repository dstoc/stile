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

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyboardConfig {
    #[serde(default = "default_true")]
    pub warp: bool,
    #[serde(default)]
    pub xkb_rules: Option<String>,
    #[serde(default)]
    pub xkb_model: Option<String>,
    #[serde(default)]
    pub xkb_layout: Option<String>,
    #[serde(default)]
    pub xkb_variant: Option<String>,
    #[serde(default)]
    pub xkb_options: Option<String>,
    #[serde(default)]
    pub repeat_rate: Option<i32>,
    #[serde(default)]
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
#[serde(deny_unknown_fields)]
pub struct MouseConfig {
    #[serde(default = "default_true")]
    pub focus_follows_mouse: bool,
    #[serde(default = "default_move_binding")]
    pub r#move: String,
    #[serde(default = "default_resize_binding")]
    pub resize: String,
}

fn default_move_binding() -> String {
    "Mod+LeftButton".to_owned()
}

fn default_resize_binding() -> String {
    "Mod+RightButton".to_owned()
}

impl Default for MouseConfig {
    fn default() -> Self {
        Self {
            focus_follows_mouse: true,
            r#move: default_move_binding(),
            resize: default_resize_binding(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CursorConfig {
    #[serde(default)]
    pub theme: Option<String>,
    #[serde(default = "default_cursor_size")]
    pub size: u32,
    #[serde(default)]
    pub warp_on_new_window: bool,
}

fn default_cursor_size() -> u32 {
    24
}

impl Default for CursorConfig {
    fn default() -> Self {
        Self {
            theme: None,
            size: default_cursor_size(),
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
#[serde(deny_unknown_fields)]
pub struct TouchpadConfig {
    #[serde(default)]
    pub tap: Option<bool>,
    #[serde(default)]
    pub natural_scroll: Option<bool>,
    #[serde(default)]
    pub tap_button_map: Option<TapButtonMap>,
    #[serde(default)]
    pub click_method: Option<ClickMethod>,
    #[serde(default)]
    pub clickfinger_button_map: Option<TapButtonMap>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionConfig {
    #[serde(default)]
    pub exec: Vec<Vec<String>>,
    #[serde(default)]
    pub exec_always: Vec<Vec<String>>,
    #[serde(default)]
    pub lock: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindingSpec {
    pub command: Command,
    #[serde(default)]
    pub warp: Option<bool>,
    #[serde(default)]
    pub repeat: bool,
    #[serde(default)]
    pub cleanup: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindingsConfig {
    #[serde(default)]
    pub press: BTreeMap<String, BindingSpec>,
    #[serde(default)]
    pub release: BTreeMap<String, BindingSpec>,
    #[serde(default)]
    pub passthrough_chord: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowRule {
    pub app_id: String,
    #[serde(default)]
    pub floating: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyChord {
    pub modifiers: u32,
    pub keysym: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PointerChord {
    pub modifiers: u32,
    pub button: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedKeyBinding {
    pub raw_chord: String,
    pub chord: KeyChord,
    pub command: Command,
    pub warp: bool,
    pub repeat: bool,
    pub cleanup: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedConfig {
    pub raw: Config,
    pub mod_mask: u32,
    pub press_bindings: Vec<ResolvedKeyBinding>,
    pub release_bindings: Vec<ResolvedKeyBinding>,
    pub move_binding: PointerChord,
    pub resize_binding: PointerChord,
    pub passthrough_chords: Vec<KeyChord>,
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

    let mod_mask = parse_primary_mod(&raw.mod_key)?;

    if let Some(rate) = raw.keyboard.repeat_rate
        && rate < 0
    {
        return Err("keyboard.repeat_rate must be >= 0".into());
    }
    if let Some(delay) = raw.keyboard.repeat_delay
        && delay < 0
    {
        return Err("keyboard.repeat_delay must be >= 0".into());
    }
    if raw.cursor.size == 0 {
        return Err("cursor.size must be > 0".into());
    }

    validate_argv_list("session.exec", &raw.session.exec)?;
    validate_argv_list("session.exec_always", &raw.session.exec_always)?;
    if let Some(lock) = &raw.session.lock {
        validate_argv("session.lock", lock)?;
    }

    for (idx, rule) in raw.window_rules.iter().enumerate() {
        if rule.app_id.trim().is_empty() {
            return Err(format!("window_rules[{idx}].app_id must not be empty"));
        }
    }

    validate_outputs(&raw.outputs)?;

    let move_binding = parse_pointer_chord(&raw.mouse.r#move, mod_mask)
        .map_err(|e| format!("mouse.move '{}': {e}", raw.mouse.r#move))?;
    let resize_binding = parse_pointer_chord(&raw.mouse.resize, mod_mask)
        .map_err(|e| format!("mouse.resize '{}': {e}", raw.mouse.resize))?;
    if move_binding == resize_binding {
        return Err("mouse.move and mouse.resize must not share the same chord".into());
    }

    let mut press_bindings = Vec::with_capacity(raw.bindings.press.len());
    let mut press_chords = BTreeSet::new();
    for (raw_chord, spec) in &raw.bindings.press {
        if spec.cleanup {
            return Err(format!(
                "bindings.press['{raw_chord}']: cleanup = true is only valid on release bindings"
            ));
        }
        spec.command
            .validates_non_empty_argv()
            .map_err(|e| format!("bindings.press['{raw_chord}']: {e}"))?;
        let chord = parse_key_chord(raw_chord, mod_mask)
            .map_err(|e| format!("bindings.press['{raw_chord}']: {e}"))?;
        if !press_chords.insert((chord.modifiers, chord.keysym)) {
            return Err(format!(
                "duplicate normalized press binding chord '{raw_chord}'"
            ));
        }
        let warp = resolve_binding_warp(&spec.command, spec.warp, raw.keyboard.warp);
        press_bindings.push(ResolvedKeyBinding {
            raw_chord: raw_chord.clone(),
            chord,
            command: spec.command.clone(),
            warp,
            repeat: spec.repeat,
            cleanup: false,
        });
    }

    let mut release_bindings = Vec::with_capacity(raw.bindings.release.len());
    let mut release_chords = BTreeSet::new();
    for (raw_chord, spec) in &raw.bindings.release {
        if spec.repeat {
            return Err(format!(
                "bindings.release['{raw_chord}']: repeat = true is not valid on release bindings"
            ));
        }
        spec.command
            .validates_non_empty_argv()
            .map_err(|e| format!("bindings.release['{raw_chord}']: {e}"))?;
        let chord = parse_key_chord(raw_chord, mod_mask)
            .map_err(|e| format!("bindings.release['{raw_chord}']: {e}"))?;
        if !release_chords.insert((chord.modifiers, chord.keysym)) {
            return Err(format!(
                "duplicate normalized release binding chord '{raw_chord}'"
            ));
        }
        if spec.cleanup && !press_chords.contains(&(chord.modifiers, chord.keysym)) {
            return Err(format!(
                "bindings.release['{raw_chord}']: cleanup = true requires a paired press binding"
            ));
        }
        let warp = resolve_binding_warp(&spec.command, spec.warp, raw.keyboard.warp);
        release_bindings.push(ResolvedKeyBinding {
            raw_chord: raw_chord.clone(),
            chord,
            command: spec.command.clone(),
            warp,
            repeat: false,
            cleanup: spec.cleanup,
        });
    }

    let mut passthrough_chords = Vec::new();
    if let Some(explicit) = &raw.bindings.passthrough_chord {
        let chord = parse_key_chord(explicit, mod_mask)
            .map_err(|e| format!("bindings.passthrough_chord '{explicit}': {e}"))?;
        passthrough_chords.push(chord);
    } else {
        for b in &press_bindings {
            if matches!(b.command, Command::BindingsPassthrough { .. }) {
                passthrough_chords.push(b.chord.clone());
            }
        }
        if passthrough_chords.is_empty() {
            passthrough_chords.push(parse_key_chord("Mod+Shift+Escape", mod_mask)?);
        }
    }

    let compiled_keymap = compile_xkb_keymap(&raw.keyboard)?;

    Ok(ValidatedConfig {
        raw,
        mod_mask,
        press_bindings,
        release_bindings,
        move_binding,
        resize_binding,
        passthrough_chords,
        compiled_keymap,
    })
}

fn resolve_binding_warp(command: &Command, explicit: Option<bool>, keyboard_warp: bool) -> bool {
    match explicit {
        Some(w) => w,
        None => keyboard_warp && command.default_keyboard_warp(),
    }
}

fn validate_argv_list(field: &str, list: &[Vec<String>]) -> Result<(), String> {
    for (idx, argv) in list.iter().enumerate() {
        validate_argv(&format!("{field}[{idx}]"), argv)?;
    }
    Ok(())
}

fn validate_argv(field: &str, argv: &[String]) -> Result<(), String> {
    if argv.is_empty() || argv[0].is_empty() {
        return Err(format!("{field} must contain a non-empty program argv[0]"));
    }
    Ok(())
}

fn validate_outputs(outputs: &[OutputConfigPatch]) -> Result<(), String> {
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

fn parse_primary_mod(name: &str) -> Result<u32, String> {
    match name.trim().to_ascii_lowercase().as_str() {
        "super" | "logo" | "mod4" => Ok(MOD_MOD4),
        "alt" | "mod1" => Ok(MOD_MOD1),
        "mod3" => Ok(MOD_MOD3),
        "mod5" => Ok(MOD_MOD5),
        other => Err(format!(
            "invalid primary mod '{other}' (expected Super/Mod4, Alt/Mod1, Mod3, or Mod5)"
        )),
    }
}

fn parse_modifiers(parts: &[&str], mod_mask: u32) -> Result<u32, String> {
    let mut mask = 0u32;
    for &part in parts {
        let bit = match part.trim().to_ascii_lowercase().as_str() {
            "mod" => mod_mask,
            "shift" => MOD_SHIFT,
            "ctrl" | "control" => MOD_CTRL,
            "alt" | "mod1" => MOD_MOD1,
            "mod3" => MOD_MOD3,
            "super" | "logo" | "mod4" => MOD_MOD4,
            "mod5" => MOD_MOD5,
            other => return Err(format!("unknown modifier '{other}'")),
        };
        if mask & bit != 0 {
            return Err(format!("duplicate modifier '{part}' in chord"));
        }
        mask |= bit;
    }
    Ok(mask)
}

pub fn parse_key_chord(raw: &str, mod_mask: u32) -> Result<KeyChord, String> {
    let parts: Vec<&str> = raw.split('+').map(str::trim).collect();
    if parts.is_empty() || parts.iter().any(|p| p.is_empty()) {
        return Err("empty key chord component".into());
    }
    let (key_part, mod_parts) = parts.split_last().unwrap();
    let modifiers = parse_modifiers(mod_parts, mod_mask)?;
    let keysym = resolve_keysym(key_part)?;
    Ok(KeyChord { modifiers, keysym })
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
    let parts: Vec<&str> = raw.split('+').map(str::trim).collect();
    if parts.is_empty() || parts.iter().any(|p| p.is_empty()) {
        return Err("empty pointer chord component".into());
    }
    let (btn_part, mod_parts) = parts.split_last().unwrap();
    let modifiers = parse_modifiers(mod_parts, mod_mask)?;
    let button = match btn_part.to_ascii_lowercase().as_str() {
        "leftbutton" | "buttonleft" | "btn_left" | "left" => BTN_LEFT,
        "rightbutton" | "buttonright" | "btn_right" | "right" => BTN_RIGHT,
        "middlebutton" | "buttonmiddle" | "btn_middle" | "middle" => BTN_MIDDLE,
        other => return Err(format!("unknown pointer button '{other}'")),
    };
    Ok(PointerChord { modifiers, button })
}

fn compile_xkb_keymap(kb: &KeyboardConfig) -> Result<Option<String>, String> {
    let any_xkb = kb.xkb_rules.is_some()
        || kb.xkb_model.is_some()
        || kb.xkb_layout.is_some()
        || kb.xkb_variant.is_some()
        || kb.xkb_options.is_some();
    if !any_xkb {
        return Ok(None);
    }

    let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap = xkb::Keymap::new_from_names(
        &ctx,
        kb.xkb_rules.as_deref().unwrap_or(""),
        kb.xkb_model.as_deref().unwrap_or(""),
        kb.xkb_layout.as_deref().unwrap_or(""),
        kb.xkb_variant.as_deref().unwrap_or(""),
        kb.xkb_options.clone(),
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .ok_or_else(|| {
        "failed to compile XKB keymap (verify xkb rules/model/layout/variant/options exist on host)"
            .to_owned()
    })?;

    Ok(Some(keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)))
}
