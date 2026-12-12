use super::*;

#[test]
fn directional_focus_visits_three_coincident_floats_through_the_cli() {
    let cfg = "version = 1\n[[window_rules]]\napp_id = 'float-test'\nfloating = true";
    let mut env = E2eEnv::start("nested", "1", cfg);
    let mut ids = Vec::new();
    for title in ["A", "B", "C"] {
        env.client
            .as_mut()
            .unwrap()
            .spawn_window("float-test", title, None, Some((260, 220)));
        env.wait_windows_count(ids.len() + 1);
        let row = env.win_by_title(title);
        ids.push(row["id"].as_str().unwrap().to_owned());
    }
    ids.sort();
    env.cli(&["--no-warp", "focus", "--window", &ids[0]]);
    for (direction, order) in [("right", [1, 2, 0]), ("left", [2, 1, 0])] {
        for index in order {
            env.cli(&["--no-warp", "focus", direction]);
            assert_eq!(
                env.cli(&["get", "focused"])["result"]["window"]["id"],
                ids[index]
            );
        }
    }
}
