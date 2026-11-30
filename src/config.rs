use std::collections::BTreeMap;
use std::env;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use xkbcommon::xkb;

use crate::command::Command;

pub const CONFIG_VERSION: u32 = 1;

pub const MOD_SHIFT: u32 = 1;
pub const MOD_CTRL: u32 = 4;
pub const MOD_MOD1: u32 = 8;
pub const MOD_MOD3: u32 = 32;
pub const MOD_MOD4: u32 = 64;
pub const MOD_MOD5: u32 = 128;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    #[serde(rename = "mod", default = "default_mod")]
    pub mod_key: String,
    #[serde(default)]
    pub keyboard: Keyboard,
    #[serde(default)]
    pub mouse: Mouse,
    #[serde(default)]
    pub cursor: Cursor,
    #[serde(default)]
    pub window_rules: Vec<WindowRule>,
    #[serde(default)]
    pub bindings: Bindings,
}
fn default_mod() -> String {
    "Super".into()
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Keyboard {
    pub warp: bool,
}
impl Default for Keyboard {
    fn default() -> Self {
        Self { warp: true }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Mouse {
    pub focus_follows_mouse: bool,
}
impl Default for Mouse {
    fn default() -> Self {
        Self {
            focus_follows_mouse: true,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Cursor {
    pub warp_on_new_window: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub command: Command,
    pub warp: Option<bool>,
}
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Bindings {
    pub press: BTreeMap<String, Binding>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowRule {
    pub app_id: String,
    #[serde(default)]
    pub floating: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyChord {
    pub modifiers: u32,
    pub keysym: u32,
}

#[derive(Debug, Clone)]
pub struct ValidatedConfig {
    pub raw: Config,
    pub mod_mask: u32,
    pub bindings: BTreeMap<KeyChord, Binding>,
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

    if raw.version != CONFIG_VERSION {
        return Err(format!("unsupported config version {}", raw.version));
    }
    let mod_mask = parse_primary_mod(&raw.mod_key)?;
    let mut bindings = BTreeMap::new();
    for (name, action) in &raw.bindings.press {
        action.command.validates_non_empty_argv()?;
        if bindings
            .insert(parse_key_chord(name, mod_mask)?, action.clone())
            .is_some()
        {
            return Err(format!("duplicate key chord {name}"));
        }
    }
    Ok(ValidatedConfig {
        raw,
        mod_mask,
        bindings,
    })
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

fn split_chord(raw: &str, mod_mask: u32) -> Result<(u32, &str), String> {
    let parts: Vec<&str> = raw.split('+').map(str::trim).collect();
    if parts.is_empty() || parts.iter().any(|p| p.is_empty()) {
        return Err("empty chord component".into());
    }
    let (&last, mod_parts) = parts.split_last().unwrap();
    Ok((parse_modifiers(mod_parts, mod_mask)?, last))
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
