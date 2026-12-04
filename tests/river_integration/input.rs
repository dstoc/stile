use super::E2eEnv;
use std::{
    fs, thread,
    time::{Duration, Instant},
};

impl E2eEnv {
    fn trace(&self) -> String {
        fs::read_to_string(self.runtime_dir.join("stile.trace")).unwrap()
    }

    fn wait_trace(&self, description: &str, ready: impl Fn(&str) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let trace = self.trace();
            if ready(&trace) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {description}: {}",
                trace
                    .lines()
                    .filter(|line| line.contains("river_xkb_binding"))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn reload(&self, config: &str) {
        fs::write(&self.cfg_path, config).unwrap();
        assert_eq!(self.cli(&["reload"])["result"]["reloaded"], true);
    }
}

#[test]
fn modifier_subscriber_observes_primary_mod_reload_press_and_release() {
    let env = E2eEnv::start("nested", "1", "version = 1");
    let mut events = env.subscribe(&["modifiers"]);
    let mut expect = |kind: &str, active: u32, primary: u32| {
        let event = events.next().unwrap();
        assert_eq!(event["event"], kind);
        assert_eq!(event["data"]["active_modifiers"], active);
        assert_eq!(event["data"]["mod_mask"], primary);
    };

    expect("snapshot", 0, 64);
    env.reload("version = 1\nmod = 'Alt'");
    expect("modifiers", 0, 8);
    let status = std::process::Command::new("wtype")
        .args(["-M", "alt", "-s", "100", "-m", "alt", "-s", "100"])
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("WAYLAND_DISPLAY", &env.wayland_display)
        .status()
        .unwrap();
    assert!(status.success());
    expect("modifiers", 8, 8);
    expect("modifiers", 0, 8);
}

#[test]
fn keymap_upload_replaces_resets_and_skips_identical_reloads() {
    let us = "version = 1\n[keyboard]\nxkb_layout = 'us'\n";
    let de = "version = 1\n[keyboard]\nxkb_layout = 'de'\n";
    let env = E2eEnv::start_with("nested", "1", us, "headless", true);
    let wait_success = |count| {
        env.wait_trace("River keymap acceptance", |trace| {
            trace
                .lines()
                .filter(|line| line.contains("river_xkb_keymap_v1@") && line.contains(".success"))
                .count()
                == count
        })
    };
    wait_success(1);
    env.reload(de);
    wait_success(2);
    fs::write(
        &env.cfg_path,
        "version = 1\n[keyboard]\nxkb_layout = 'not-a-layout'",
    )
    .unwrap();
    assert_eq!(
        env.cli_raw(&["reload"]).1["error"]["code"],
        "invalid_config"
    );
    assert_eq!(
        env.cli(&["get", "config"])["result"]["keyboard"]["xkb_layout"],
        "de"
    );
    env.reload("version = 1");
    wait_success(3);
    env.reload("version = 1");
    env.cli(&["get", "state"]);
    assert_eq!(env.trace().matches(".create_keymap(").count(), 3);
}

#[test]
#[ignore = "requires an isolated libinput seat with the test keyboard and clickpad; see agent-environment.md"]
fn device_overrides_apply_once_and_reset_to_defaults() {
    fn config(tap: bool, map: &str, method: &str) -> String {
        format!(
            "version = 1\n[touchpad]\ntap = {tap}\nnatural_scroll = {tap}\ntap_button_map = '{map}'\nclick_method = '{method}'\nclickfinger_button_map = '{map}'"
        )
    }
    let initial = config(true, "lmr", "clickfinger") + "\n[keyboard]\nrepeat_rate = 41";
    let changed = config(false, "lrm", "button_areas") + "\n[keyboard]\nrepeat_delay = 310";
    let env = E2eEnv::start_with("nested", "1", &initial, "headless,libinput", true);
    let settings = [
        ("tap", 1, 0),
        ("natural_scroll", 1, 0),
        ("tap_button_map", 1, 0),
        ("click_method", 2, 1),
        ("clickfinger_button_map", 1, 0),
    ];
    env.wait_trace("initial keyboard and clickpad settings", |trace| {
        trace.contains(".set_repeat_info(41, 600)")
            && settings
                .iter()
                .all(|(key, _, _)| trace.contains(&format!(".set_{key}(")))
    });
    env.reload(&initial);
    env.reload(&changed);
    env.reload("version = 1");
    env.reload("version = 1");
    env.cli(&["get", "state"]);
    let trace = env.trace();
    let keyboard = trace
        .lines()
        .find(|line| {
            line.contains("river_input_device_v1@")
                && line.contains(".name")
                && line.contains("Stile Test Keyboard")
        })
        .expect("virtual keyboard announcement");
    let proxy = keyboard
        .split("river_input_device_v1@")
        .nth(1)
        .unwrap()
        .split('.')
        .next()
        .unwrap();
    let setter = format!("river_input_device_v1@{proxy}.set_repeat_info(");
    let repeats: Vec<_> = trace
        .lines()
        .filter_map(|line| {
            line.split_once(&setter)
                .map(|(_, args)| args.trim_end_matches(')'))
        })
        .collect();
    assert_eq!(repeats, ["41, 600", "25, 310", "25, 600"]);
    for (key, first, second) in settings {
        let requests: Vec<u32> = trace
            .lines()
            .filter(|line| line.contains(&format!(".set_{key}(")))
            .map(|line| {
                line.rsplit_once(", ")
                    .unwrap()
                    .1
                    .trim_end_matches(')')
                    .parse()
                    .unwrap()
            })
            .collect();
        let default = trace
            .lines()
            .find_map(|line| line.split_once(&format!(".{key}_default")))
            .map(|(_, arg)| {
                arg.trim_start_matches([',', ' ', '('])
                    .trim_end_matches(')')
                    .parse::<u32>()
                    .unwrap()
            })
            .unwrap_or_else(|| panic!("no advertised {key} default"));
        assert_eq!(requests, [first, second, default], "{key}");
    }
}

#[test]
fn held_keys_keep_the_original_release_action_and_stop_repeating_on_release() {
    let config = |release| {
        format!(
            r#"version = 1
[keyboard]
repeat_delay = 100
repeat_rate = 15
[bindings.press]
F6 = {{ command = {{ op = "spawn", argv = ["sh", "-c", "echo press >> $XDG_RUNTIME_DIR/keys"] }} }}
F7 = {{ command = {{ op = "spawn", argv = ["sh", "-c", "echo repeat >> $XDG_RUNTIME_DIR/repeats"] }}, repeat = true }}
[bindings.release]
F6 = {{ command = {{ op = "spawn", argv = ["sh", "-c", "echo {release} >> $XDG_RUNTIME_DIR/keys"] }}, cleanup = true }}
"#
        )
    };
    let env = E2eEnv::start("nested", "1", &config("old"));
    let key = |name: &str, millis: &str| {
        std::process::Command::new("wtype")
            .args(["-P", name, "-s", millis, "-p", name, "-s", "150"])
            .env("XDG_RUNTIME_DIR", &env.runtime_dir)
            .env("WAYLAND_DISPLAY", &env.wayland_display)
            .spawn()
            .unwrap()
    };
    let keys = env.runtime_dir.join("keys");
    let wait_keys = |expected: &str| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while fs::read_to_string(&keys).unwrap_or_default() != expected {
            assert!(
                Instant::now() < deadline,
                "expected key log {expected:?}, got {:?}",
                fs::read_to_string(&keys)
            );
            thread::sleep(Duration::from_millis(20));
        }
    };
    env.cli(&["get", "state"]);
    let mut held = key("F6", "1800");
    wait_keys("press\n");
    env.reload(&config("new"));
    assert!(held.wait().unwrap().success());
    wait_keys("press\nold\n");
    assert!(key("F6", "100").wait().unwrap().success());
    wait_keys("press\nold\npress\nnew\n");

    assert!(key("F7", "700").wait().unwrap().success());
    let repeats = env.runtime_dir.join("repeats");
    let after_release = fs::read_to_string(&repeats).unwrap();
    assert!(
        after_release.lines().count() >= 3,
        "expected keyboard repeat: {after_release:?}"
    );
    thread::sleep(Duration::from_millis(250));
    assert_eq!(fs::read_to_string(repeats).unwrap(), after_release);
}

#[test]
fn release_binding_waits_for_the_key_and_modifiers_in_either_order() {
    let cfg = r#"
version = 1
[bindings.release]
"Mod+l" = { command = { op = "workspace", target = 2 }, wait_for_modifiers = true }
"#;
    for key_first in [true, false] {
        let env = E2eEnv::start_with("nested", "1", cfg, "headless", true);
        env.cli(&["workspace", "1"]);
        env.wait_trace("keyboard modifier watch", |trace| {
            trace.contains(".modifiers_watch(")
        });
        let args = if key_first {
            [
                "-M", "logo", "-s", "100", "-P", "l", "-s", "100", "-p", "l", "-s", "1500", "-m",
                "logo",
            ]
        } else {
            [
                "-M", "logo", "-s", "100", "-P", "l", "-s", "100", "-m", "logo", "-s", "1500",
                "-p", "l",
            ]
        };
        let mut keyboard = std::process::Command::new("wtype")
            .args(args)
            .env("XDG_RUNTIME_DIR", &env.runtime_dir)
            .env("WAYLAND_DISPLAY", &env.wayland_display)
            .spawn()
            .unwrap();
        env.wait_trace("first half of the release", |trace| {
            trace.lines().any(|line| {
                if key_first {
                    line.contains("river_xkb_binding_v1@") && line.contains(".released,")
                } else {
                    line.contains(".modifiers_update,") && line.contains("(64, 0)")
                }
            })
        });
        assert_eq!(env.cli(&["get", "state"])["result"]["focused_workspace"], 1);
        assert!(keyboard.wait().unwrap().success());
        let deadline = Instant::now() + Duration::from_secs(5);
        while env.cli(&["get", "state"])["result"]["focused_workspace"] != 2 {
            assert!(Instant::now() < deadline, "release binding did not run");
            thread::sleep(Duration::from_millis(20));
        }
    }
}
