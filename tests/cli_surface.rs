//! The command surface through the binary: every command's help, usage
//! errors, `info`, completions.

use std::process::Output;

use assert_cmd::Command;
use serde_json::Value;

/// Every command and subcommand, as `tps <these> --help` takes them.
const COMMANDS: &[&[&str]] = &[
    &[],
    &["index"],
    &["search"],
    &["events"],
    &["get"],
    &["scan"],
    &["moments"],
    &["describe"],
    &["listen"],
    &["mirror"],
    &["models"],
    &["models", "get"],
    &["audio"],
    &["import"],
    &["people"],
    &["albums"],
    &["status"],
    &["show"],
    &["self-update"],
    &["completions"],
    &["info"],
];

fn tps(args: &[&str]) -> Output {
    Command::cargo_bin("tps")
        .expect("the binary builds")
        .args(args)
        .output()
        .expect("the binary runs")
}

#[test]
fn every_commands_help_renders() {
    for c in COMMANDS {
        let mut args = c.to_vec();
        args.push("--help");
        let out = tps(&args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert!(!out.stdout.is_empty(), "{args:?} printed no help");
    }
}

#[test]
fn an_unknown_command_is_a_usage_error() {
    assert_eq!(tps(&["no-such-command"]).status.code(), Some(2));
}

#[test]
fn info_names_the_spec_and_needs_no_sign_in() {
    let out = tps(&["info"]);
    let v: Value = serde_json::from_slice(&out.stdout).expect("info is JSON");
    assert_eq!(v["schema"], "cli-info/v1");
    assert_eq!(v["spec"], "piekstra-cli/1");
    assert_eq!(v["name"], "tps");
    assert_eq!(v["auth"]["required"], false);
}

#[test]
fn completions_render() {
    for shell in ["bash", "zsh", "fish"] {
        assert!(tps(&["completions", shell]).status.success(), "{shell}");
    }
}
