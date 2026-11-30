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
        ("floats stash", json!({"op":"floats","mode":"stash"})),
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
