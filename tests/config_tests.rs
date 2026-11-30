use stile::config::parse_and_validate;

#[test]
fn example_config_validates_and_rejects_alias_collisions() {
    let example = include_str!("../examples/config.toml");
    let cfg = parse_and_validate(example).unwrap();
    assert_eq!(cfg.bindings.len(), cfg.raw.bindings.press.len());
    let dup = r#"
version=1
[bindings.press]
"Mod+h"={command={op="focus",direction="left"}}
"Super+h"={command={op="focus",direction="right"}}
"#;
    assert!(parse_and_validate(dup).is_err());
    assert!(
        parse_and_validate(
            r#"version=1
[bindings.press]
"Mod+x"={command={op="spawn",argv=[]}}"#
        )
        .is_err()
    );
}
