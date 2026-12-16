//! The desired state: estate.toml read into typed structs, with every field
//! checked so a typo fails loudly instead of being ignored.

use crate::toml::{self, Doc, TVal};

#[derive(Debug, Clone)]
pub struct Prices {
    pub source: String,
    pub checked: String,
    pub note: String,
    pub shared_cpu_month: f64,
    pub shared_ram_included_mb: f64,
    pub performance_cpu_month: f64,
    pub performance_ram_included_mb: f64,
    pub extra_ram_gb_month: f64,
    pub volume_gb_month: f64,
    pub dedicated_ipv4_month: f64,
}

impl Prices {
    /// Monthly price of a machine running all month.
    pub fn machine_month(&self, cpu_kind: &str, cpus: u32, memory_mb: u32) -> f64 {
        let (per_cpu, incl) = if cpu_kind == "performance" {
            (self.performance_cpu_month, self.performance_ram_included_mb)
        } else {
            (self.shared_cpu_month, self.shared_ram_included_mb)
        };
        let included = incl * cpus as f64;
        let extra_gb = ((memory_mb as f64 - included).max(0.0)) / 1024.0;
        per_cpu * cpus as f64 + extra_gb * self.extra_ram_gb_month
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Volume {
    pub name: String,
    pub size_gb: u32,
}

/// Where a BuildKit build secret's value comes from at deploy time. Only these
/// two: estate.toml names a source, it can never run an arbitrary command.
#[derive(Debug, Clone, PartialEq)]
pub enum SecretSource {
    /// The output of `gh auth token` (the logged-in GitHub CLI).
    Gh,
    /// An environment variable of the process running `deploy`.
    Env(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct BuildSecret {
    /// The id the Dockerfile mounts: `RUN --mount=type=secret,id=<id>`.
    pub id: String,
    pub source: SecretSource,
}

/// Parses `"id=gh"` or `"id=env:VAR"`.
pub fn parse_build_secret(v: &str) -> Result<BuildSecret, String> {
    let (id, src) = v
        .split_once('=')
        .ok_or_else(|| format!("`{v}` should be \"id=gh\" or \"id=env:VAR\""))?;
    let (id, src) = (id.trim(), src.trim());
    let ok_id = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    };
    if !ok_id(id) {
        return Err(format!("`{v}`: bad secret id `{id}`"));
    }
    let source = if src == "gh" {
        SecretSource::Gh
    } else if let Some(var) = src.strip_prefix("env:") {
        if var.is_empty() || !var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!("`{v}`: bad environment variable name `{var}`"));
        }
        SecretSource::Env(var.to_string())
    } else {
        return Err(format!(
            "`{v}`: unknown source `{src}` (use \"gh\" or \"env:VAR\")"
        ));
    };
    Ok(BuildSecret {
        id: id.to_string(),
        source,
    })
}

#[derive(Debug, Clone)]
pub struct App {
    pub name: String,
    pub repo: String,
    pub region: String,
    pub cpu_kind: String,
    pub cpus: u32,
    pub memory_mb: u32,
    pub machines: u32,
    pub always_on: bool,
    pub why_always_on: Option<String>,
    pub volumes: Vec<Volume>,
    pub secrets: Vec<String>,
    pub hostnames: Vec<String>,
    pub health: String,
    pub backup_workflow: Option<String>,
    /// BuildKit secrets `deploy` passes as `--build-secret` (names + sources only).
    pub build_secrets: Vec<BuildSecret>,
    /// Free text for humans; shown by `plan` next to the app.
    #[allow(dead_code)]
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DnsZone {
    pub zone: String,
    /// (name relative to zone, "@" for the apex; TYPE; value)
    pub records: Vec<(String, String, String)>,
}

#[derive(Debug, Clone)]
pub struct Estate {
    pub owner: String,
    pub prices: Prices,
    pub apps: Vec<App>,
    pub dns: Vec<DnsZone>,
}

impl Estate {
    pub fn app(&self, name: &str) -> Result<&App, String> {
        self.apps
            .iter()
            .find(|a| a.name == name)
            .ok_or_else(|| format!("no app `{name}` in estate.toml"))
    }
}

fn table_keys(doc: &Doc, table: &str, allowed: &[&str]) -> Result<(), String> {
    for (k, _) in doc.table(table).unwrap_or(&[]) {
        if !allowed.contains(&k.as_str()) {
            return Err(format!(
                "[{table}]: unknown key `{k}` (allowed: {})",
                allowed.join(", ")
            ));
        }
    }
    Ok(())
}

fn req<'a>(doc: &'a Doc, t: &str, k: &str) -> Result<&'a TVal, String> {
    doc.get(t, k).ok_or_else(|| format!("[{t}]: missing `{k}`"))
}
fn req_str(doc: &Doc, t: &str, k: &str) -> Result<String, String> {
    req(doc, t, k)?
        .str()
        .map(str::to_string)
        .ok_or_else(|| format!("[{t}] {k}: expected a string"))
}
fn req_f(doc: &Doc, t: &str, k: &str) -> Result<f64, String> {
    req(doc, t, k)?
        .float()
        .ok_or_else(|| format!("[{t}] {k}: expected a number"))
}
fn req_u(doc: &Doc, t: &str, k: &str) -> Result<u32, String> {
    let n = req(doc, t, k)?
        .int()
        .ok_or_else(|| format!("[{t}] {k}: expected an integer"))?;
    u32::try_from(n).map_err(|_| format!("[{t}] {k}: out of range"))
}
fn opt_str(doc: &Doc, t: &str, k: &str) -> Result<Option<String>, String> {
    match doc.get(t, k) {
        None => Ok(None),
        Some(v) => v
            .str()
            .map(|s| Some(s.to_string()))
            .ok_or_else(|| format!("[{t}] {k}: expected a string")),
    }
}
fn opt_strs(doc: &Doc, t: &str, k: &str) -> Result<Vec<String>, String> {
    match doc.get(t, k) {
        None => Ok(Vec::new()),
        Some(v) => v
            .strs()
            .ok_or_else(|| format!("[{t}] {k}: expected an array of strings")),
    }
}

pub fn load(src: &str) -> Result<Estate, String> {
    let doc = toml::parse(src)?;
    for (name, _) in &doc.tables {
        let ok = name.is_empty()
            || name == "estate"
            || name == "prices"
            || name.starts_with("app.")
            || name.starts_with("dns.");
        if !ok {
            return Err(format!("unknown table [{name}]"));
        }
    }
    if doc.table("").is_some_and(|kv| !kv.is_empty()) {
        return Err("keys before the first [table] are not allowed".into());
    }
    table_keys(&doc, "estate", &["owner"])?;
    let owner = req_str(&doc, "estate", "owner")?;

    let p = "prices";
    table_keys(
        &doc,
        p,
        &[
            "source",
            "checked",
            "note",
            "shared_cpu_month",
            "shared_ram_included_mb",
            "performance_cpu_month",
            "performance_ram_included_mb",
            "extra_ram_gb_month",
            "volume_gb_month",
            "dedicated_ipv4_month",
        ],
    )?;
    let prices = Prices {
        source: req_str(&doc, p, "source")?,
        checked: req_str(&doc, p, "checked")?,
        note: opt_str(&doc, p, "note")?.unwrap_or_default(),
        shared_cpu_month: req_f(&doc, p, "shared_cpu_month")?,
        shared_ram_included_mb: req_f(&doc, p, "shared_ram_included_mb")?,
        performance_cpu_month: req_f(&doc, p, "performance_cpu_month")?,
        performance_ram_included_mb: req_f(&doc, p, "performance_ram_included_mb")?,
        extra_ram_gb_month: req_f(&doc, p, "extra_ram_gb_month")?,
        volume_gb_month: req_f(&doc, p, "volume_gb_month")?,
        dedicated_ipv4_month: req_f(&doc, p, "dedicated_ipv4_month")?,
    };

    let mut apps = Vec::new();
    for name in doc.children("app") {
        let t = toml::join_path(&["app", &name]);
        table_keys(
            &doc,
            &t,
            &[
                "repo",
                "region",
                "cpu_kind",
                "cpus",
                "memory_mb",
                "machines",
                "always_on",
                "why_always_on",
                "volumes",
                "secrets",
                "hostnames",
                "health",
                "backup_workflow",
                "build_secrets",
                "note",
            ],
        )?;
        let cpu_kind = req_str(&doc, &t, "cpu_kind")?;
        if cpu_kind != "shared" && cpu_kind != "performance" {
            return Err(format!(
                "[{t}] cpu_kind: expected \"shared\" or \"performance\""
            ));
        }
        let always_on = req(&doc, &t, "always_on")?
            .bool()
            .ok_or_else(|| format!("[{t}] always_on: expected true or false"))?;
        let mut volumes = Vec::new();
        for v in opt_strs(&doc, &t, "volumes")? {
            let (vn, size) = v
                .split_once(':')
                .ok_or_else(|| format!("[{t}] volumes: `{v}` should be \"name:size_gb\""))?;
            let size_gb = size
                .trim()
                .parse()
                .map_err(|_| format!("[{t}] volumes: bad size in `{v}`"))?;
            volumes.push(Volume {
                name: vn.trim().to_string(),
                size_gb,
            });
        }
        let mut build_secrets: Vec<BuildSecret> = Vec::new();
        for v in opt_strs(&doc, &t, "build_secrets")? {
            let b = parse_build_secret(&v).map_err(|e| format!("[{t}] build_secrets: {e}"))?;
            if build_secrets.iter().any(|x| x.id == b.id) {
                return Err(format!("[{t}] build_secrets: `{}` given twice", b.id));
            }
            build_secrets.push(b);
        }
        let health = req_str(&doc, &t, "health")?;
        if !health.starts_with("https://") {
            return Err(format!("[{t}] health: must be an https:// URL"));
        }
        apps.push(App {
            repo: req_str(&doc, &t, "repo")?,
            region: req_str(&doc, &t, "region")?,
            cpu_kind,
            cpus: req_u(&doc, &t, "cpus")?,
            memory_mb: req_u(&doc, &t, "memory_mb")?,
            machines: if doc.get(&t, "machines").is_some() {
                req_u(&doc, &t, "machines")?
            } else {
                1
            },
            always_on,
            why_always_on: opt_str(&doc, &t, "why_always_on")?.filter(|s| !s.trim().is_empty()),
            volumes,
            secrets: opt_strs(&doc, &t, "secrets")?,
            hostnames: opt_strs(&doc, &t, "hostnames")?,
            health,
            backup_workflow: opt_str(&doc, &t, "backup_workflow")?,
            build_secrets,
            note: opt_str(&doc, &t, "note")?,
            name,
        });
    }

    let mut dns = Vec::new();
    for zone in doc.children("dns") {
        let t = toml::join_path(&["dns", &zone]);
        table_keys(&doc, &t, &["records"])?;
        let mut records = Vec::new();
        for r in opt_strs(&doc, &t, "records")? {
            let mut it = r.splitn(3, ' ');
            let (Some(n), Some(ty), Some(val)) = (it.next(), it.next(), it.next()) else {
                return Err(format!(
                    "[{t}] records: `{r}` should be \"name TYPE value\""
                ));
            };
            let ty = ty.to_ascii_uppercase();
            if !crate::dns::SUPPORTED.contains(&ty.as_str()) {
                return Err(format!(
                    "[{t}] records: type {ty} not supported ({})",
                    crate::dns::SUPPORTED.join(", ")
                ));
            }
            records.push((n.to_string(), ty, val.trim().to_string()));
        }
        dns.push(DnsZone { zone, records });
    }

    Ok(Estate {
        owner,
        prices,
        apps,
        dns,
    })
}

#[cfg(test)]
pub(crate) const SAMPLE: &str = r#"
[estate]
owner = "acme"

[prices]
source = "https://example.test/pricing"
checked = "2026-12-16"
shared_cpu_month = 2.19
shared_ram_included_mb = 256
performance_cpu_month = 33.0
performance_ram_included_mb = 2048
extra_ram_gb_month = 6.0
volume_gb_month = 0.15
dedicated_ipv4_month = 2.0

[app.web]
repo = "Web"
region = "lhr"
cpu_kind = "shared"
cpus = 1
memory_mb = 512
always_on = true
why_always_on = "runs an hourly job in-process"
volumes = ["web_data:1"]
secrets = ["A", "B"]
health = "https://web.example.test/health"
backup_workflow = "db-backup.yml"
build_secrets = ["gh_token=gh", "npm=env:NPM_TOKEN"]

[app.sleepy]
repo = "Sleepy"
region = "lhr"
cpu_kind = "shared"
cpus = 1
memory_mb = 256
always_on = false
health = "https://sleepy.example.test/health"

[dns."example.test"]
records = ["@ MX 10 mx.example.test", "_dmarc TXT v=DMARC1; p=none"]
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_sample() {
        let e = load(SAMPLE).unwrap();
        assert_eq!(e.apps.len(), 2);
        let w = e.app("web").unwrap();
        assert_eq!(
            w.volumes,
            vec![Volume {
                name: "web_data".into(),
                size_gb: 1
            }]
        );
        assert_eq!(w.machines, 1);
        assert_eq!(
            e.dns[0].records[1],
            ("_dmarc".into(), "TXT".into(), "v=DMARC1; p=none".into())
        );
    }

    #[test]
    fn prices_match_published_presets() {
        let p = load(SAMPLE).unwrap().prices;
        // Fly's published list, checked 16 Dec 2026.
        for (kind, cpus, mb, want) in [
            ("shared", 1, 256, 2.19),
            ("shared", 1, 512, 3.69),
            ("shared", 1, 1024, 6.70),
            ("shared", 2, 2048, 13.39),
            ("performance", 1, 2048, 33.0),
            ("performance", 2, 4096, 66.0),
        ] {
            let got = p.machine_month(kind, cpus, mb);
            assert!(
                (got - want).abs() < 0.02,
                "{kind} {cpus}x {mb}MB: {got} vs {want}"
            );
        }
    }

    #[test]
    fn typos_fail_loudly() {
        let bad = SAMPLE.replace("always_on = false", "alwayson = false");
        assert!(load(&bad).unwrap_err().contains("unknown key `alwayson`"));
        let bad = SAMPLE.replace(
            "cpu_kind = \"shared\"\ncpus = 1\nmemory_mb = 256",
            "cpu_kind = \"big\"\ncpus = 1\nmemory_mb = 256",
        );
        assert!(load(&bad).unwrap_err().contains("cpu_kind"));
        let bad = SAMPLE.replace("@ MX", "@ SRV");
        assert!(load(&bad).unwrap_err().contains("not supported"));
    }

    #[test]
    fn build_secrets_parse_strictly() {
        let e = load(SAMPLE).unwrap();
        assert_eq!(
            e.app("web").unwrap().build_secrets,
            vec![
                BuildSecret {
                    id: "gh_token".into(),
                    source: SecretSource::Gh
                },
                BuildSecret {
                    id: "npm".into(),
                    source: SecretSource::Env("NPM_TOKEN".into())
                },
            ]
        );
        assert!(e.app("sleepy").unwrap().build_secrets.is_empty());
        for bad in [
            "gh_token",
            "=gh",
            "a b=gh",
            "x=env:",
            "x=env:A-B",
            "x=cmd:cat ~/.ssh/id_ed25519",
            "x=$(whoami)",
        ] {
            assert!(parse_build_secret(bad).is_err(), "{bad}");
        }
        let twice = SAMPLE.replace(
            "build_secrets = [\"gh_token=gh\", \"npm=env:NPM_TOKEN\"]",
            "build_secrets = [\"a=gh\", \"a=env:X\"]",
        );
        assert!(load(&twice).unwrap_err().contains("given twice"));
    }
}
