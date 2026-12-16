//! Compare three layers per app: estate.toml (what we intend), fly.toml on
//! GitHub (what the next deploy will apply) and the live machines (what runs).

use crate::estate::{App, Estate};
use crate::json::Value;
use crate::live::{self, FlyConfig, LiveApp, Source};

#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub app: String,
    /// "config" (fly.toml vs estate), "live" (Fly vs estate), "policy", "estate"
    pub layer: &'static str,
    pub field: String,
    pub want: String,
    pub have: String,
}

impl Finding {
    fn new(
        app: &str,
        layer: &'static str,
        field: &str,
        want: impl ToString,
        have: impl ToString,
    ) -> Self {
        Finding {
            app: app.into(),
            layer,
            field: field.into(),
            want: want.to_string(),
            have: have.to_string(),
        }
    }
    pub fn to_json(&self) -> Value {
        Value::Obj(vec![
            ("app".into(), Value::Str(self.app.clone())),
            ("layer".into(), Value::Str(self.layer.into())),
            ("field".into(), Value::Str(self.field.clone())),
            ("want".into(), Value::Str(self.want.clone())),
            ("have".into(), Value::Str(self.have.clone())),
        ])
    }
}

fn opt<T: ToString>(v: &Option<T>) -> String {
    v.as_ref()
        .map(T::to_string)
        .unwrap_or_else(|| "unset".into())
}

fn want_autostop(a: &App) -> (&'static str, u32) {
    if a.always_on {
        ("off", 1)
    } else {
        ("stop", 0)
    }
}

fn autostop_ok(a: &App, autostop: &str, min: u32) -> (bool, bool) {
    if a.always_on {
        (autostop == "off", min >= 1)
    } else {
        (autostop == "stop" || autostop == "suspend", min == 0)
    }
}

pub fn check_config(a: &App, c: &FlyConfig) -> Vec<Finding> {
    let mut f = Vec::new();
    let mut add = |field: &str, want: String, have: String| {
        f.push(Finding::new(&a.name, "config", field, want, have))
    };
    if c.app.as_deref() != Some(a.name.as_str()) {
        add("app", a.name.clone(), opt(&c.app));
    }
    if c.region.as_deref() != Some(a.region.as_str()) {
        add("primary_region", a.region.clone(), opt(&c.region));
    }
    // Fly's defaults when [[vm]] leaves them out.
    let kind = c.cpu_kind.clone().unwrap_or_else(|| "shared".into());
    if kind != a.cpu_kind {
        add("cpu_kind", a.cpu_kind.clone(), kind);
    }
    if c.cpus.unwrap_or(1) != a.cpus {
        add("cpus", a.cpus.to_string(), c.cpus.unwrap_or(1).to_string());
    }
    if c.memory_mb != Some(a.memory_mb) {
        add("memory_mb", a.memory_mb.to_string(), opt(&c.memory_mb));
    }
    let (want_stop, want_min) = want_autostop(a);
    let have_stop = c.autostop.clone().unwrap_or_else(|| "unset".into());
    let have_min = c.min_running.unwrap_or(0);
    let (stop_ok, min_ok) = autostop_ok(a, &have_stop, have_min);
    if !stop_ok {
        add("auto_stop_machines", want_stop.into(), have_stop);
    }
    if !min_ok {
        add(
            "min_machines_running",
            want_min.to_string(),
            have_min.to_string(),
        );
    }
    let mut want_mounts: Vec<String> = a.volumes.iter().map(|v| v.name.clone()).collect();
    let mut have_mounts = c.mounts.clone();
    want_mounts.sort();
    have_mounts.sort();
    if want_mounts != have_mounts {
        add("mounts", want_mounts.join(","), have_mounts.join(","));
    }
    f
}

fn set_diff(want: &[String], have: &[String]) -> (Vec<String>, Vec<String>) {
    let missing = want.iter().filter(|w| !have.contains(w)).cloned().collect();
    let extra = have.iter().filter(|h| !want.contains(h)).cloned().collect();
    (missing, extra)
}

pub fn check_live(a: &App, l: &LiveApp) -> Vec<Finding> {
    let mut f = Vec::new();
    let name = a.name.as_str();
    if l.machines.len() as u32 != a.machines {
        f.push(Finding::new(
            name,
            "live",
            "machines",
            a.machines,
            l.machines.len(),
        ));
    }
    for m in &l.machines {
        let field = |x: &str| format!("{}.{x}", m.id);
        if m.region != a.region {
            f.push(Finding::new(
                name,
                "live",
                &field("region"),
                &a.region,
                &m.region,
            ));
        }
        if m.cpu_kind != a.cpu_kind {
            f.push(Finding::new(
                name,
                "live",
                &field("cpu_kind"),
                &a.cpu_kind,
                &m.cpu_kind,
            ));
        }
        if m.cpus != a.cpus {
            f.push(Finding::new(name, "live", &field("cpus"), a.cpus, m.cpus));
        }
        if m.memory_mb != a.memory_mb {
            f.push(Finding::new(
                name,
                "live",
                &field("memory_mb"),
                a.memory_mb,
                m.memory_mb,
            ));
        }
        let (want_stop, want_min) = want_autostop(a);
        let (stop_ok, min_ok) = autostop_ok(a, &m.autostop, m.min_running);
        if !stop_ok {
            f.push(Finding::new(
                name,
                "live",
                &field("autostop"),
                want_stop,
                &m.autostop,
            ));
        }
        if !min_ok {
            f.push(Finding::new(
                name,
                "live",
                &field("min_machines_running"),
                want_min,
                m.min_running,
            ));
        }
    }
    for v in &a.volumes {
        match l.volumes.iter().find(|x| x.name == v.name) {
            None => f.push(Finding::new(
                name,
                "live",
                &format!("volume {}", v.name),
                format!("{} GB", v.size_gb),
                "missing",
            )),
            Some(x) if x.size_gb != v.size_gb => f.push(Finding::new(
                name,
                "live",
                &format!("volume {}", v.name),
                format!("{} GB", v.size_gb),
                format!("{} GB", x.size_gb),
            )),
            _ => {}
        }
    }
    for x in &l.volumes {
        if !a.volumes.iter().any(|v| v.name == x.name) {
            // Volumes are billed even when nothing uses them.
            f.push(Finding::new(
                name,
                "live",
                &format!("volume {}", x.name),
                "not declared",
                format!("{} GB ({})", x.size_gb, x.id),
            ));
        }
    }
    let (missing, extra) = set_diff(&a.secrets, &l.secrets);
    for s in missing {
        f.push(Finding::new(
            name,
            "live",
            &format!("secret {s}"),
            "set",
            "missing",
        ));
    }
    for s in extra {
        f.push(Finding::new(
            name,
            "live",
            &format!("secret {s}"),
            "not declared",
            "set",
        ));
    }
    if l.dedicated_ipv4 > 0 {
        f.push(Finding::new(
            name,
            "live",
            "dedicated IPv4",
            "none (shared v4 is free)",
            l.dedicated_ipv4,
        ));
    }
    let (missing, extra) = set_diff(&a.hostnames, &l.hostnames);
    for h in missing {
        f.push(Finding::new(
            name,
            "live",
            &format!("certificate {h}"),
            "present",
            "missing",
        ));
    }
    for h in extra {
        f.push(Finding::new(
            name,
            "live",
            &format!("certificate {h}"),
            "not declared",
            "present",
        ));
    }
    f
}

pub fn check_policy(a: &App) -> Vec<Finding> {
    let mut f = Vec::new();
    if a.always_on && a.why_always_on.is_none() {
        f.push(Finding::new(
            &a.name,
            "policy",
            "why_always_on",
            "a written reason",
            "none",
        ));
    }
    f
}

pub struct Plan {
    pub findings: Vec<Finding>,
    /// Apps that could not be read at all, with the error.
    pub errors: Vec<(String, String)>,
}

pub fn plan(e: &Estate, src: &dyn Source, only: Option<&str>) -> Result<Plan, String> {
    let mut findings = Vec::new();
    let mut errors = Vec::new();
    let fly_apps = src.apps()?;
    if only.is_none() {
        for name in &fly_apps {
            if e.app(name).is_err() {
                findings.push(Finding::new(
                    name,
                    "estate",
                    "app",
                    "declared in estate.toml",
                    "exists on Fly",
                ));
            }
        }
    }
    for a in &e.apps {
        if only.is_some_and(|o| o != a.name) {
            continue;
        }
        if !fly_apps.contains(&a.name) {
            findings.push(Finding::new(
                &a.name,
                "estate",
                "app",
                "exists on Fly",
                "missing",
            ));
            continue;
        }
        findings.extend(check_policy(a));
        match src
            .fly_toml(&e.owner, &a.repo)
            .and_then(|t| live::parse_fly_toml(&t))
        {
            Ok(c) => findings.extend(check_config(a, &c)),
            Err(err) => errors.push((a.name.clone(), format!("fly.toml: {err}"))),
        }
        match live::read_app(src, &a.name) {
            Ok(l) => findings.extend(check_live(a, &l)),
            Err(err) => errors.push((a.name.clone(), err)),
        }
    }
    Ok(Plan { findings, errors })
}

pub fn render(e: &Estate, p: &Plan, only: Option<&str>) -> String {
    let mut out = String::new();
    for a in &e.apps {
        if only.is_some_and(|o| o != a.name) {
            continue;
        }
        let mine: Vec<&Finding> = p.findings.iter().filter(|f| f.app == a.name).collect();
        let errs: Vec<&(String, String)> = p.errors.iter().filter(|(n, _)| *n == a.name).collect();
        if mine.is_empty() && errs.is_empty() {
            out.push_str(&format!("  ok    {}\n", a.name));
            continue;
        }
        out.push_str(&format!("  DRIFT {}\n", a.name));
        for f in mine {
            out.push_str(&format!(
                "        [{}] {}: want {}, have {}\n",
                f.layer, f.field, f.want, f.have
            ));
        }
        for (_, err) in errs {
            out.push_str(&format!("        [error] couldn't check: {err}\n"));
        }
    }
    for f in p.findings.iter().filter(|f| e.app(&f.app).is_err()) {
        out.push_str(&format!(
            "  DRIFT {}\n        [{}] {}: want {}, have {}\n",
            f.app, f.layer, f.field, f.want, f.have
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estate;
    use crate::live::{LiveVolume, Machine};

    fn web() -> App {
        estate::load(estate::SAMPLE)
            .unwrap()
            .app("web")
            .unwrap()
            .clone()
    }

    fn machine() -> Machine {
        Machine {
            id: "m1".into(),
            state: "started".into(),
            region: "lhr".into(),
            cpu_kind: "shared".into(),
            cpus: 1,
            memory_mb: 512,
            autostop: "off".into(),
            min_running: 1,
            mounts: vec!["web_data".into()],
        }
    }

    fn live() -> LiveApp {
        LiveApp {
            machines: vec![machine()],
            volumes: vec![LiveVolume {
                id: "vol_1".into(),
                name: "web_data".into(),
                size_gb: 1,
            }],
            secrets: vec!["A".into(), "B".into()],
            dedicated_ipv4: 0,
            hostnames: vec![],
        }
    }

    #[test]
    fn in_step_is_quiet() {
        assert!(check_live(&web(), &live()).is_empty());
        assert!(check_policy(&web()).is_empty());
    }

    #[test]
    fn spots_live_drift() {
        let mut l = live();
        l.machines[0].memory_mb = 2048;
        l.machines[0].autostop = "stop".into();
        l.secrets = vec!["A".into(), "C".into()];
        l.volumes.push(LiveVolume {
            id: "vol_2".into(),
            name: "orphan".into(),
            size_gb: 3,
        });
        l.dedicated_ipv4 = 1;
        let f = check_live(&web(), &l);
        let fields: Vec<&str> = f.iter().map(|x| x.field.as_str()).collect();
        assert_eq!(
            fields,
            vec![
                "m1.memory_mb",
                "m1.autostop",
                "volume orphan",
                "secret B",
                "secret C",
                "dedicated IPv4"
            ]
        );
    }

    #[test]
    fn always_on_needs_a_reason() {
        let mut a = web();
        a.why_always_on = None;
        assert_eq!(check_policy(&a)[0].field, "why_always_on");
    }

    #[test]
    fn sleeping_app_running_all_day_is_drift() {
        // The classic case: declared asleep, live min_machines_running = 1.
        let mut a = web();
        a.always_on = false;
        let f = check_live(&a, &live());
        assert_eq!(f[0].field, "m1.autostop");
        assert_eq!(f[1].field, "m1.min_machines_running");
    }

    #[test]
    fn config_layer() {
        let c = live::parse_fly_toml(
            "app = \"web\"\nprimary_region = \"lhr\"\n[http_service]\nauto_stop_machines = \"off\"\nmin_machines_running = 1\n[mounts]\nsource = \"web_data\"\n[[vm]]\ncpus = 1\nmemory = \"512mb\"\n",
        )
        .unwrap();
        assert!(check_config(&web(), &c).is_empty());
        let c2 = FlyConfig {
            memory_mb: Some(1024),
            ..c
        };
        assert_eq!(check_config(&web(), &c2)[0].field, "memory_mb");
    }
}
