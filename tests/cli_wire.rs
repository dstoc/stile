use clap::{CommandFactory, Parser};
use serde_json::json;
use stile::cli::{Cli, to_command};

#[test]
fn direct_cli_commands_use_the_wire_schema() {
    Cli::command().debug_assert();
    for (args, expected) in [
        ("get windows", json!({"op":"get","what":"windows"})),
        ("move left", json!({"op":"move","direction":"left"})),
        (
            "floating",
            json!({"op":"floating","mode":"toggle","window":null}),
        ),
        (
            "fullscreen on --window x",
            json!({"op":"fullscreen","mode":"on","window":"x"}),
        ),
        ("close --window y", json!({"op":"close","window":"y"})),
        ("floats", json!({"op":"floats","mode":"toggle"})),
        ("floats stash", json!({"op":"floats","mode":"stash"})),
        ("floats restore", json!({"op":"floats","mode":"restore"})),
        (
            "floats restore --window win-a",
            json!({"op":"restore_float","window":"win-a"}),
        ),
        (
            "floats restore --window win-a --instance manager-a",
            json!({"op":"restore_float","window":"win-a","instance":"manager-a"}),
        ),
        (
            "subscribe workspace modifiers",
            json!({"op":"subscribe","topics":["workspace","modifiers"]}),
        ),
        ("reload", json!({"op":"reload"})),
        ("exit", json!({"op":"exit"})),
    ] {
        let cli = Cli::try_parse_from(
            ["stile", "--no-warp"]
                .into_iter()
                .chain(args.split_whitespace()),
        )
        .unwrap();
        assert_eq!(cli.warp_override(), Some(false));
        assert_eq!(json!(to_command(cli.subcommand).unwrap()), expected);
    }
}

#[test]
fn offline_config_check_and_cli_errors_are_machine_readable() {
    use std::process::Command;
    let bin = env!("CARGO_BIN_EXE_stile");
    let directory = std::env::temp_dir().join(format!("stile-cli-check-{}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let file = directory.join("config.toml");
    std::fs::write(&file, "version = 1\n[keyboard]\nxkb_layout = 'us'\n").unwrap();
    let check = || {
        Command::new(bin)
            .args(["config", "check", "--config"])
            .arg(&file)
            .output()
            .unwrap()
    };
    let good = check();
    assert!(good.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&good.stdout).unwrap(),
        json!({"ok":true,"config":file,"version":1,"press_bindings":0,"release_bindings":0,"window_rules":0,"outputs":0,"keymap_compiled":true})
    );
    std::fs::write(&file, "version = 999").unwrap();
    let invalid = check();
    std::fs::remove_file(&file).unwrap();
    assert!(!invalid.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&invalid.stdout).unwrap()["error"]["code"],
        "invalid_config"
    );
    for (args, code) in [
        (vec!["get", "state"], "no_socket"),
        (
            vec!["floats", "stash", "--window", "win-a"],
            "invalid_arguments",
        ),
        (
            vec!["floats", "restore", "--instance", "manager-a"],
            "invalid_arguments",
        ),
        (
            vec!["outputs", "swap-workspaces", "only-one"],
            "invalid_arguments",
        ),
        (vec!["request", "--json", "broken"], "invalid_arguments"),
        (
            vec!["--socket", file.to_str().unwrap(), "get", "state"],
            "transport_error",
        ),
    ] {
        let out = Command::new(bin)
            .args(args)
            .env_remove("STILE_SOCKET")
            .env_remove("XDG_RUNTIME_DIR")
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["error"]["code"],
            code
        );
    }
    std::fs::remove_dir(directory).unwrap();
}

#[test]
fn subscription_prints_records_in_order_and_exits_on_eof() {
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
        process::{Command, Stdio},
    };
    let path = std::env::temp_dir().join(format!("stile-cli-stream-{}.sock", std::process::id()));
    let listener = UnixListener::bind(&path).unwrap();
    let cli = Command::new(env!("CARGO_BIN_EXE_stile"))
        .arg("--socket")
        .arg(&path)
        .args(["--warp", "subscribe", "focus"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let timeout = Timespec {
        tv_sec: 5,
        tv_nsec: 0,
    };
    assert_eq!(
        poll(&mut [PollFd::new(&listener, PollFlags::IN)], Some(&timeout)).unwrap(),
        1,
        "CLI never connected"
    );
    let (mut peer, _) = listener.accept().unwrap();
    peer.set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .unwrap();
    let mut request = String::new();
    BufReader::new(&peer).read_line(&mut request).unwrap();
    let wire: serde_json::Value = serde_json::from_str(&request).unwrap();
    assert_eq!(
        wire["command"],
        json!({"op":"subscribe","topics":["focus"]})
    );
    assert!(wire["warp"].is_null());
    peer.write_all(b"{\"sequence\":1}\r\n\n{\"sequence\":2}\n")
        .unwrap();
    drop(peer);
    let out = cli.wait_with_output().unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"{\"sequence\":1}\n{\"sequence\":2}\n");
}

#[test]
fn grouped_commands_report_invalid_targets_and_resolve_restart_paths() {
    let parse = |args: &[&str]| {
        let cli = Cli::try_parse_from(["stile"].into_iter().chain(args.iter().copied())).unwrap();
        to_command(cli.subcommand)
    };
    assert_eq!(
        json!(parse(&["focus", "layer", "other"]).unwrap()),
        json!({"op":"focus_layer","layer":"other"})
    );
    for (args, msg) in [
        (
            vec!["focus", "layer", "both"],
            "focus layer requires tiled|floating|other",
        ),
        (
            vec!["split", "sideways"],
            "unknown split subcommand 'sideways'",
        ),
    ] {
        assert_eq!(parse(&args).unwrap_err(), msg);
    }
    assert_eq!(
        Cli::try_parse_from(["stile", "restart", "--binary", ""])
            .unwrap_err()
            .kind(),
        clap::error::ErrorKind::InvalidValue
    );
    let dir = std::env::current_dir().unwrap();
    assert_eq!(
        json!(parse(&["restart", "--binary", "bin/stile"]).unwrap())["binary"],
        json!(dir.join("bin/stile"))
    );
}
