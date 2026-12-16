//! End-to-end: the real binary against saved, made-up Fly state (no network).

use std::process::Command;

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/sample");

fn run(args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_tronk-estate"))
        .args(["--estate", &format!("{DIR}/estate.toml"), "--from", DIR])
        .args(args)
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr),
    )
}

#[test]
fn catches_the_paused_app_that_never_slept() {
    let (code, out) = run(&["plan"]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("ok    shop"), "{out}");
    assert!(out.contains("DRIFT blog"), "{out}");
    assert!(
        out.contains("[config] auto_stop_machines: want stop, have off"),
        "{out}"
    );
    assert!(
        out.contains("[config] min_machines_running: want 0, have 1"),
        "{out}"
    );
    assert!(out.contains("autostop: want stop, have off"), "{out}");
}

#[test]
fn json_plan_is_parseable_and_names_fields() {
    let (_, out) = run(&["plan", "blog", "--json"]);
    assert!(out.starts_with("{\"findings\":["), "{out}");
    assert!(out.contains("\"layer\":\"live\""), "{out}");
}

#[test]
fn cost_counts_the_wasted_machine() {
    let (code, out) = run(&["cost", "--json"]);
    assert_eq!(code, 0, "{out}");
    // Two always-on 512 MB machines + two 1 GB volumes.
    assert!(out.contains("\"fixed_month\":7.68"), "{out}");
}

#[test]
fn apply_shows_the_fly_toml_fix() {
    let (code, out) = run(&["apply", "blog"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("+   auto_stop_machines = \"stop\""), "{out}");
    assert!(out.contains("+   min_machines_running = 0"), "{out}");
    assert!(out.contains("--pr"), "{out}");
    let (_, out) = run(&["apply", "shop"]);
    assert!(out.contains("already matches"), "{out}");
}

#[test]
fn bad_input_is_an_error_not_a_pass() {
    let (code, out) = run(&["plan", "nope"]);
    assert_eq!(code, 1, "{out}");
    let (code, _) = run(&["deploy", "shop", "--yes"]);
    assert_eq!(code, 1, "deploy must refuse fixtures");
}

#[test]
fn validate_is_offline_and_strict() {
    let (code, out) = run(&["validate"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("ok (2 apps, 0 DNS zones)"), "{out}");

    let dir = std::env::temp_dir().join(format!("te-validate-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bad = dir.join("typo.toml");
    std::fs::write(&bad, "[estate]\nowner = \"x\"\ntypo = 1\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_tronk-estate"))
        .args(["--estate", bad.to_str().unwrap(), "validate"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown key `typo`"));
    std::fs::remove_dir_all(&dir).ok();
}
