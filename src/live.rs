//! What actually exists: Fly machines/volumes/secret NAMES/IPs/certs through the
//! installed `fly` CLI, and each app's fly.toml from GitHub through `gh`.
//! Secret values are never requested; digests are dropped on read.

use crate::json::{self, Value};
use crate::toml::{self, TVal};
use std::path::PathBuf;
use std::process::Command;

pub trait Source {
    fn apps(&self) -> Result<Vec<String>, String>;
    /// kind is one of "machines", "volumes", "secrets", "ips", "certs".
    fn app_json(&self, app: &str, kind: &str) -> Result<Value, String>;
    fn fly_toml(&self, owner: &str, repo: &str) -> Result<String, String>;
}

pub struct Cli;

pub fn run(cmd: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(cmd)
        .args(args)
        .output()
        .map_err(|e| format!("could not run `{cmd}`: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let first = err
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim();
        return Err(format!("`{cmd} {}` failed: {first}", args.join(" ")));
    }
    String::from_utf8(out.stdout).map_err(|_| format!("`{cmd}` printed invalid UTF-8"))
}

impl Source for Cli {
    fn apps(&self) -> Result<Vec<String>, String> {
        let v = json::parse(&run("fly", &["apps", "list", "--json"])?)?;
        Ok(v.arr()
            .iter()
            .filter_map(|a| a.get("Name").and_then(Value::str))
            .map(str::to_string)
            .collect())
    }
    fn app_json(&self, app: &str, kind: &str) -> Result<Value, String> {
        let sub: &[&str] = match kind {
            "machines" => &["machines", "list"],
            "volumes" => &["volumes", "list"],
            "secrets" => &["secrets", "list"],
            "ips" => &["ips", "list"],
            "certs" => &["certs", "list"],
            _ => return Err(format!("unknown kind {kind}")),
        };
        let mut args: Vec<&str> = sub.to_vec();
        args.extend(["-a", app, "--json"]);
        json::parse(&run("fly", &args)?)
    }
    fn fly_toml(&self, owner: &str, repo: &str) -> Result<String, String> {
        let path = format!("repos/{owner}/{repo}/contents/fly.toml");
        run(
            "gh",
            &["api", "-H", "Accept: application/vnd.github.raw", &path],
        )
    }
}

/// Offline source: a directory of `apps.json`, `<app>.<kind>.json` and
/// `<repo>.fly.toml` files. Used by the tests and by `--from DIR`.
pub struct Fixtures(pub PathBuf);

impl Fixtures {
    fn read(&self, name: &str) -> Result<String, String> {
        let p = self.0.join(name);
        std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))
    }
}

impl Source for Fixtures {
    fn apps(&self) -> Result<Vec<String>, String> {
        let v = json::parse(&self.read("apps.json")?)?;
        Ok(v.arr()
            .iter()
            .filter_map(Value::str)
            .map(str::to_string)
            .collect())
    }
    fn app_json(&self, app: &str, kind: &str) -> Result<Value, String> {
        json::parse(&self.read(&format!("{app}.{kind}.json"))?)
    }
    fn fly_toml(&self, _owner: &str, repo: &str) -> Result<String, String> {
        self.read(&format!("{repo}.fly.toml"))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Machine {
    pub id: String,
    pub state: String,
    pub region: String,
    pub cpu_kind: String,
    pub cpus: u32,
    pub memory_mb: u32,
    /// "off", "stop" or "suspend"
    pub autostop: String,
    pub min_running: u32,
    pub mounts: Vec<String>,
}

impl Machine {
    pub fn always_on(&self) -> bool {
        self.autostop == "off" || self.min_running >= 1
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LiveVolume {
    pub id: String,
    pub name: String,
    pub size_gb: u32,
}

#[derive(Debug, Clone, Default)]
pub struct LiveApp {
    pub machines: Vec<Machine>,
    pub volumes: Vec<LiveVolume>,
    pub secrets: Vec<String>,
    pub dedicated_ipv4: u32,
    pub hostnames: Vec<String>,
}

fn autostop_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::Bool(true)) => "stop".into(),
        Some(Value::Str(s)) => s.clone(),
        // Absent or false: Fly does not stop the machine.
        _ => "off".into(),
    }
}

pub fn read_app(src: &dyn Source, app: &str) -> Result<LiveApp, String> {
    let ms = src.app_json(app, "machines")?;
    let mut machines = Vec::new();
    for m in ms.arr() {
        let s = |p: &[&str]| m.at(p).and_then(Value::str).unwrap_or("").to_string();
        let n = |p: &[&str]| m.at(p).and_then(Value::num).unwrap_or(0.0) as u32;
        let svc = m.at(&["config", "services"]).map(Value::arr).unwrap_or(&[]);
        let first = svc.first();
        machines.push(Machine {
            id: s(&["id"]),
            state: s(&["state"]),
            region: s(&["region"]),
            cpu_kind: s(&["config", "guest", "cpu_kind"]),
            cpus: n(&["config", "guest", "cpus"]),
            memory_mb: n(&["config", "guest", "memory_mb"]),
            autostop: autostop_of(first.and_then(|x| x.get("autostop"))),
            min_running: first
                .and_then(|x| x.get("min_machines_running"))
                .and_then(Value::num)
                .unwrap_or(0.0) as u32,
            mounts: m
                .at(&["config", "mounts"])
                .map(Value::arr)
                .unwrap_or(&[])
                .iter()
                .filter_map(|x| x.get("name").and_then(Value::str).map(str::to_string))
                .collect(),
        });
    }
    let volumes = src
        .app_json(app, "volumes")?
        .arr()
        .iter()
        .map(|v| LiveVolume {
            id: v.get("id").and_then(Value::str).unwrap_or("").to_string(),
            name: v.get("name").and_then(Value::str).unwrap_or("").to_string(),
            size_gb: v.get("size_gb").and_then(Value::num).unwrap_or(0.0) as u32,
        })
        .collect();
    // Names only: accept ["NAME"] fixtures or fly's [{"name":..,"digest":..}].
    let secrets = src
        .app_json(app, "secrets")?
        .arr()
        .iter()
        .filter_map(|s| {
            s.str()
                .or_else(|| s.get("name").and_then(Value::str))
                .map(str::to_string)
        })
        .collect();
    let dedicated_ipv4 = src
        .app_json(app, "ips")?
        .arr()
        .iter()
        .filter(|i| i.get("Type").and_then(Value::str) == Some("v4"))
        .count() as u32;
    let hostnames = src
        .app_json(app, "certs")?
        .arr()
        .iter()
        .filter_map(|c| c.get("hostname").and_then(Value::str).map(str::to_string))
        .collect();
    Ok(LiveApp {
        machines,
        volumes,
        secrets,
        dedicated_ipv4,
        hostnames,
    })
}

/// The settings we manage, as written in an app's fly.toml.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FlyConfig {
    pub app: Option<String>,
    pub region: Option<String>,
    pub cpu_kind: Option<String>,
    pub cpus: Option<u32>,
    pub memory_mb: Option<u32>,
    pub autostop: Option<String>,
    pub min_running: Option<u32>,
    pub mounts: Vec<String>,
}

/// "512mb", "1gb", "2048" or an integer -> MB.
pub fn parse_memory(v: &TVal) -> Option<u32> {
    if let Some(n) = v.int() {
        return u32::try_from(n).ok();
    }
    let s = v.str()?.trim().to_ascii_lowercase();
    let (num, mult) = if let Some(n) = s.strip_suffix("gb") {
        (n, 1024.0)
    } else if let Some(n) = s.strip_suffix("mb") {
        (n, 1.0)
    } else {
        (s.as_str(), 1.0)
    };
    let f: f64 = num.trim().parse().ok()?;
    Some((f * mult).round() as u32)
}

pub fn parse_fly_toml(src: &str) -> Result<FlyConfig, String> {
    let d = toml::parse(src).map_err(|e| format!("fly.toml: {e}"))?;
    let svc = if d.table("http_service").is_some() {
        "http_service"
    } else {
        "services[0]"
    };
    let autostop = d.get(svc, "auto_stop_machines").map(|v| match v {
        TVal::Bool(true) => "stop".to_string(),
        TVal::Bool(false) => "off".to_string(),
        TVal::Str(s) => s.clone(),
        _ => "?".to_string(),
    });
    let mut mounts = Vec::new();
    if let Some(s) = d.get("mounts", "source").and_then(TVal::str) {
        mounts.push(s.to_string());
    }
    let mut i = 0;
    while let Some(s) = d.get(&format!("mounts[{i}]"), "source").and_then(TVal::str) {
        mounts.push(s.to_string());
        i += 1;
    }
    Ok(FlyConfig {
        app: d.get("", "app").and_then(TVal::str).map(str::to_string),
        region: d
            .get("", "primary_region")
            .and_then(TVal::str)
            .map(str::to_string),
        cpu_kind: d
            .get("vm[0]", "cpu_kind")
            .and_then(TVal::str)
            .map(str::to_string),
        cpus: d
            .get("vm[0]", "cpus")
            .and_then(TVal::int)
            .and_then(|n| u32::try_from(n).ok()),
        memory_mb: d.get("vm[0]", "memory").and_then(parse_memory),
        autostop,
        min_running: d
            .get(svc, "min_machines_running")
            .and_then(TVal::int)
            .and_then(|n| u32::try_from(n).ok()),
        mounts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_units() {
        assert_eq!(parse_memory(&TVal::Str("512mb".into())), Some(512));
        assert_eq!(parse_memory(&TVal::Str("1gb".into())), Some(1024));
        assert_eq!(parse_memory(&TVal::Str("2048MB".into())), Some(2048));
        assert_eq!(parse_memory(&TVal::Int(256)), Some(256));
        assert_eq!(parse_memory(&TVal::Str("lots".into())), None);
    }

    #[test]
    fn fly_toml_fields() {
        let c = parse_fly_toml(
            "app = \"x\"\nprimary_region = \"lhr\"\n[http_service]\nauto_stop_machines = \"off\"\nmin_machines_running = 1\n[mounts]\nsource = \"x_data\"\ndestination = \"/data\"\n[[vm]]\ncpus = 2\nmemory = \"2048mb\"\n",
        )
        .unwrap();
        assert_eq!(c.autostop.as_deref(), Some("off"));
        assert_eq!(c.min_running, Some(1));
        assert_eq!(c.memory_mb, Some(2048));
        assert_eq!(c.cpus, Some(2));
        assert_eq!(c.cpu_kind, None);
        assert_eq!(c.mounts, vec!["x_data"]);
    }
}
