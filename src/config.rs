use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::path::{Path, PathBuf};

use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use xkbcommon::xkb;

use crate::command::{Command, OutputConfigPatch};

pub const CONFIG_VERSION: u32 = 1;

crate::command::keywords! {
    #[repr(u32)]
    ModifierName:
        Shift = 1 => MOD_SHIFT,
        Ctrl ["control"] = 4 => MOD_CTRL,
        Mod1 ["alt"] = 8 => MOD_MOD1,
        Mod3 = 32 => MOD_MOD3,
        Mod4 ["super", "logo"] = 64 => MOD_MOD4,
        Mod5 = 128 => MOD_MOD5;

    #[repr(u32)]
    PointerButton:
        Left ["leftbutton", "buttonleft", "btn_left"] = 0x110 => BTN_LEFT,
        Right ["rightbutton", "buttonright", "btn_right"] = 0x111 => BTN_RIGHT,
        Middle ["middlebutton", "buttonmiddle", "btn_middle"] = 0x112 => BTN_MIDDLE;

    #[repr(u32)]
    pub TapButtonMap: Lrm = 0, Lmr = 1;
    #[repr(u32)]
    pub ClickMethod: None = 0, ButtonAreas = 1, Clickfinger = 2;
}

fn default_mod() -> String {
    "Super".to_owned()
}

// Section declarations provide both the strict root's fields and each nested table's defaults.
macro_rules! config_tables {
    ($($section:ident: $name:ident $(+ $extra:ident)? {
        $($key:ident: $ty:ty $(= $value:expr)?),* $(,)?
    })+) => {
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct Config {
            pub version: u32,
            #[serde(rename = "mod", default = "default_mod")]
            pub mod_key: String,
            $(#[serde(default)] pub $section: $name,)+
            #[serde(default)]
            pub window_rules: Vec<WindowRule>,
            #[serde(default)]
            pub outputs: Vec<OutputConfigPatch>,
        }

        $(
            #[derive(Debug, Clone, PartialEq, $($extra,)? Serialize, Deserialize)]
            #[serde(default, deny_unknown_fields)]
            pub struct $name {
                $(pub $key: $ty),*
            }
            impl Default for $name {
                fn default() -> Self {
                    Self { $($key: config_tables!(@default $($value)?)),* }
                }
            }
        )+
    };
    (@default $value:expr) => { $value };
    (@default) => { Default::default() };
}

config_tables! {
    keyboard: KeyboardConfig + Eq {
        warp: bool = true,
        xkb_rules: Option<String>,
        xkb_model: Option<String>,
        xkb_layout: Option<String>,
        xkb_variant: Option<String>,
        xkb_options: Option<String>,
        repeat_rate: Option<i32>,
        repeat_delay: Option<i32>,
    }

    mouse: MouseConfig + Eq {
        focus_follows_mouse: bool = true,
        r#move: String = "Mod+LeftButton".into(),
        resize: String = "Mod+RightButton".into(),
    }

    cursor: CursorConfig + Eq {
        theme: Option<String>,
        size: u32 = 24,
        warp_on_new_window: bool,
    }

    touchpad: TouchpadConfig + Eq {
        tap: Option<bool>,
        natural_scroll: Option<bool>,
        tap_button_map: Option<TapButtonMap>,
        click_method: Option<ClickMethod>,
        clickfinger_button_map: Option<TapButtonMap>,
    }

    session: SessionConfig + Eq {
        exec: Vec<Vec<String>>,
        exec_always: Vec<Vec<String>>,
    }

    bindings: BindingsConfig {
        press: BTreeMap<String, BindingSpec>,
        release: BTreeMap<String, BindingSpec>,
        passthrough_chord: Option<String>,
    }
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
    #[serde(default)]
    pub wait_for_modifiers: bool,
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
    require! {
        raw.version == CONFIG_VERSION => "unsupported config version {} (expected {CONFIG_VERSION})", raw.version;
    }

    let primary = raw.mod_key.trim().to_ascii_lowercase();
    let mod_mask = primary_bit(&primary).ok_or_else(|| {
        format!("invalid primary mod '{primary}' (expected Super/Mod4, Alt/Mod1, Mod3, or Mod5)")
    })?;

    for (name, value) in [
        ("repeat_rate", raw.keyboard.repeat_rate),
        ("repeat_delay", raw.keyboard.repeat_delay),
    ] {
        require! { value.is_none_or(|v| v >= 0) => "keyboard.{name} must be >= 0"; }
    }
    require! { raw.cursor.size > 0 => "cursor.size must be > 0"; }

    for (name, commands) in [
        ("exec", &raw.session.exec),
        ("exec_always", &raw.session.exec_always),
    ] {
        for (i, argv) in commands.iter().enumerate() {
            require! {
                argv.first().is_some_and(|program| !program.is_empty()) =>
                    "session.{name}[{i}] must contain a non-empty program argv[0]";
            }
        }
    }
    for (idx, rule) in raw.window_rules.iter().enumerate() {
        require! { !rule.app_id.trim().is_empty() => "window_rules[{idx}].app_id must not be empty"; }
    }

    validate_output_patches(&raw.outputs)?;

    let move_binding = parse_pointer_chord(&raw.mouse.r#move, mod_mask)
        .map_err(|e| format!("mouse.move '{}': {e}", raw.mouse.r#move))?;
    let resize_binding = parse_pointer_chord(&raw.mouse.resize, mod_mask)
        .map_err(|e| format!("mouse.resize '{}': {e}", raw.mouse.resize))?;
    require! {
        move_binding != resize_binding => "mouse.move and mouse.resize must not share the same chord";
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
            if spec.wait_for_modifiers {
                if press {
                    return Err(error(
                        "wait_for_modifiers is only valid on release bindings",
                    ));
                }
                if spec.cleanup {
                    return Err(error("wait_for_modifiers cannot delay a cleanup binding"));
                }
                if chord.modifiers == 0 {
                    return Err(error("wait_for_modifiers requires a chord with modifiers"));
                }
            }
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
                wait_for_modifiers: spec.wait_for_modifiers,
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
    if bindings
        .values()
        .any(|b| b.passthrough && b.release.as_ref().is_some_and(|r| r.wait_for_modifiers))
    {
        return Err("wait_for_modifiers cannot be used on a passthrough recovery chord".into());
    }
    Ok(bindings)
}

pub(crate) fn validate_output_patches(outputs: &[OutputConfigPatch]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for output in outputs {
        let name = &output.name;
        require! {
            !name.trim().is_empty() => "output configuration name must not be empty";
            seen.insert(name) => "duplicate output name '{name}' in [[outputs]]";
            output.scale.is_none_or(|v| v.is_finite() && v > 0.0) => "output '{name}' scale must be finite and > 0";
        }
        if let Some(mode) = output.mode {
            require! {
                mode.width > 0 && mode.height > 0 && mode.refresh_mhz > 0 =>
                    "output '{name}' mode width, height, and refresh_mhz must be > 0";
            }
        }
    }
    Ok(())
}

fn primary_bit(name: &str) -> Option<u32> {
    match ModifierName::from_str(name, true).ok()? {
        ModifierName::Shift | ModifierName::Ctrl => None,
        primary => Some(primary as u32),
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
        let bit = if part.eq_ignore_ascii_case("mod") {
            mod_mask
        } else {
            ModifierName::from_str(part, true)
                .map_err(|_| format!("unknown modifier '{}'", part.to_ascii_lowercase()))?
                as u32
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
    let mut sym = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS);
    // Preserve exact single-letter keysyms such as "H". Named keysyms may use mixed case.
    if sym.raw() == 0 && name.len() > 1 {
        sym = xkb::keysym_from_name(name, xkb::KEYSYM_CASE_INSENSITIVE);
    }
    match sym.raw() {
        0 => Err(format!("unknown XKB keysym '{name}'")),
        code => Ok(code),
    }
}

pub fn parse_pointer_chord(raw: &str, mod_mask: u32) -> Result<PointerChord, String> {
    let (modifiers, btn_part) = split_chord(raw, mod_mask)?;
    let button = PointerButton::from_str(btn_part, true)
        .map_err(|_| format!("unknown pointer button '{}'", btn_part.to_ascii_lowercase()))?
        as u32;
    Ok(PointerChord { modifiers, button })
}

impl KeyboardConfig {
    pub(crate) fn repeat(&self) -> (i32, i32) {
        (
            self.repeat_rate.unwrap_or(25),
            self.repeat_delay.unwrap_or(600),
        )
    }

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
