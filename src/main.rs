//! tronk-estate: estate-as-code for Fly.io.
//!
//!   tronk-estate validate               estate.toml parses and meets policy (offline)
//!   tronk-estate plan [APP] [--json]    drift: estate.toml vs fly.toml vs live
//!   tronk-estate cost [--json]          monthly cost from live state
//!   tronk-estate dns [ZONE]             declared DNS records vs what resolves
//!   tronk-estate apply APP [--pr]       make fly.toml match (PR; merge is human)
//!   tronk-estate deploy APP [--yes]     backup -> deploy -> health -> drift -> agent stop
//!
//! Options: --estate FILE (default ./estate.toml, then $TRONK_ESTATE_FILE,
//! then $XDG_CONFIG_HOME/tronk-estate/estate.toml, i.e. ~/.config/...); --from DIR reads saved fixtures instead
//! of calling fly/gh. Exit codes: 0 in step, 2 drift found, 1 error.

mod cost;
mod dns;
mod estate;
mod json;
mod live;
mod ops;
mod plan;
mod toml;

use json::Value;
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "usage: tronk-estate [--estate FILE] [--from DIR] <validate | plan [APP] [--json] | cost [--json] | dns [ZONE] | apply APP [--pr] | deploy APP [--yes]>";

fn estate_path(flag: Option<String>) -> PathBuf {
    if let Some(f) = flag {
        return PathBuf::from(f);
    }
    let here = PathBuf::from("estate.toml");
    if here.exists() {
        return here;
    }
    if let Some(f) = std::env::var_os("TRONK_ESTATE_FILE") {
        return PathBuf::from(f);
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
        });
    config.join("tronk-estate/estate.toml")
}

fn main() -> ExitCode {
    match real_main() {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("tronk-estate: {e}");
            ExitCode::from(1)
        }
    }
}

fn real_main() -> Result<u8, String> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut take = |flag: &str| -> Result<Option<String>, String> {
        match args.iter().position(|a| a == flag) {
            None => Ok(None),
            Some(i) if i + 1 < args.len() => {
                let v = args.remove(i + 1);
                args.remove(i);
                Ok(Some(v))
            }
            Some(_) => Err(format!("{flag} needs a value")),
        }
    };
    let estate_flag = take("--estate")?;
    let from = take("--from")?;
    let mut has = |flag: &str| match args.iter().position(|a| a == flag) {
        Some(i) => {
            args.remove(i);
            true
        }
        None => false,
    };
    let as_json = has("--json");
    let yes = has("--yes");
    let pr = has("--pr");
    if has("--help") || has("-h") || args.is_empty() {
        println!("{HELP}");
        return Ok(0);
    }
    if let Some(bad) = args.iter().find(|a| a.starts_with('-')) {
        return Err(format!("unknown option {bad}\n{HELP}"));
    }

    let path = estate_path(estate_flag);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let e = estate::load(&text).map_err(|err| format!("{}: {err}", path.display()))?;

    // Offline: the file parses (unknown keys are errors) and meets policy.
    // For CI on the repo that holds estate.toml; never touches Fly.
    if args[0] == "validate" {
        if args.len() > 1 {
            return Err(format!("validate takes no arguments\n{HELP}"));
        }
        let findings: Vec<_> = e.apps.iter().flat_map(plan::check_policy).collect();
        for f in &findings {
            println!(
                "  POLICY {}: {}: want {}, have {}",
                f.app, f.field, f.want, f.have
            );
        }
        if findings.is_empty() {
            println!(
                "{}: ok ({} apps, {} DNS zones)",
                path.display(),
                e.apps.len(),
                e.dns.len()
            );
            return Ok(0);
        }
        return Ok(2);
    }

    let cli = live::Cli;
    let fixtures = from.map(|d| live::Fixtures(PathBuf::from(d)));
    let src: &dyn live::Source = match &fixtures {
        Some(f) => f,
        None => &cli,
    };
    // Any command that talks to Fly ends by stopping the agent.
    let _agent = fixtures.is_none().then_some(ops::FlyAgentGuard);

    let cmd = args.remove(0);
    let arg = args.first().cloned();
    if args.len() > 1 {
        return Err(format!("too many arguments\n{HELP}"));
    }
    match cmd.as_str() {
        "plan" => {
            if let Some(a) = &arg {
                e.app(a)?;
            }
            let p = plan::plan(&e, src, arg.as_deref())?;
            if as_json {
                let v = Value::Obj(vec![
                    (
                        "findings".into(),
                        Value::Arr(p.findings.iter().map(plan::Finding::to_json).collect()),
                    ),
                    (
                        "errors".into(),
                        Value::Arr(
                            p.errors
                                .iter()
                                .map(|(a, m)| Value::Str(format!("{a}: {m}")))
                                .collect(),
                        ),
                    ),
                ]);
                println!("{}", v.to_json());
            } else {
                print!("{}", plan::render(&e, &p, arg.as_deref()));
            }
            // Errors mean "couldn't check", which is never reported as clean.
            Ok(if p.findings.is_empty() && p.errors.is_empty() {
                0
            } else {
                2
            })
        }
        "cost" => {
            let (rows, errors) = cost::costs(&e, src)?;
            if as_json {
                println!("{}", cost::to_json(&e, &rows, &errors).to_json());
            } else {
                print!("{}", cost::render(&e, &rows, &errors));
            }
            Ok(if errors.is_empty() { 0 } else { 2 })
        }
        "dns" => {
            let server = dns::resolver()?;
            let lookup = |n: &str, t: &str| dns::query(server, n, t);
            let mut drift = false;
            for z in &e.dns {
                if arg.as_deref().is_some_and(|a| a != z.zone) {
                    continue;
                }
                let found = dns::check_zone(z, &lookup);
                if found.is_empty() {
                    println!("  ok    {} ({} records)", z.zone, z.records.len());
                    continue;
                }
                drift = true;
                println!("  DRIFT {}", z.zone);
                for f in found {
                    if let Some(err) = f.error {
                        println!("        {} {}: couldn't check: {err}", f.name, f.ty);
                    }
                    for m in f.missing {
                        println!("        {} {}: declared but not served: {m}", f.name, f.ty);
                    }
                    for x in f.extra {
                        println!("        {} {}: served but not declared: {x}", f.name, f.ty);
                    }
                }
            }
            Ok(if drift { 2 } else { 0 })
        }
        "apply" => {
            let app = arg.ok_or("apply needs an APP")?;
            print!("{}", ops::apply(&e, src, &app, pr)?);
            Ok(0)
        }
        "deploy" => {
            if fixtures.is_some() {
                return Err("deploy can't run against --from fixtures".into());
            }
            let app = arg.ok_or("deploy needs an APP")?;
            ops::deploy(&e, src, &app, yes, &mut |m| println!("  {m}"))?;
            Ok(0)
        }
        other => Err(format!("unknown command {other}\n{HELP}")),
    }
}
