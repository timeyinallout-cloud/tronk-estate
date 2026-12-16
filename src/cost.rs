//! Monthly cost from live state x the published prices in estate.toml.
//! Honest about what it can't know: a machine that sleeps when idle is billed
//! for its awake time, which Fly's machine list doesn't tell us, so those are
//! shown as a range (0 .. the full-month price) rather than a guess.

use crate::estate::{Estate, Prices};
use crate::json::Value;
use crate::live::{self, LiveApp, Source};

#[derive(Debug, Clone)]
pub struct AppCost {
    pub app: String,
    pub always_on: bool,
    pub machines: f64,
    pub volumes: f64,
    pub ipv4: f64,
    /// Full-month machine price of the sleepers, i.e. the worst case.
    pub sleeper_ceiling: f64,
    pub size: String,
}

impl AppCost {
    pub fn fixed(&self) -> f64 {
        self.machines + self.volumes + self.ipv4
    }
}

pub fn app_cost(p: &Prices, app: &str, l: &LiveApp) -> AppCost {
    let mut machines = 0.0;
    let mut ceiling = 0.0;
    let mut always_on = false;
    let mut sizes = Vec::new();
    for m in &l.machines {
        let price = p.machine_month(&m.cpu_kind, m.cpus, m.memory_mb);
        sizes.push(format!("{} {}x {}MB", m.cpu_kind, m.cpus, m.memory_mb));
        if m.always_on() {
            machines += price;
            always_on = true;
        } else {
            ceiling += price;
        }
    }
    let gb: u32 = l.volumes.iter().map(|v| v.size_gb).sum();
    AppCost {
        app: app.to_string(),
        always_on,
        machines,
        volumes: gb as f64 * p.volume_gb_month,
        ipv4: l.dedicated_ipv4 as f64 * p.dedicated_ipv4_month,
        sleeper_ceiling: ceiling,
        size: sizes.join(", "),
    }
}

/// Priced apps, and apps that couldn't be read (name, error).
pub type Costs = (Vec<AppCost>, Vec<(String, String)>);

pub fn costs(e: &Estate, src: &dyn Source) -> Result<Costs, String> {
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for app in src.apps()? {
        match live::read_app(src, &app) {
            Ok(l) => out.push(app_cost(&e.prices, &app, &l)),
            Err(err) => errors.push((app, err)),
        }
    }
    Ok((out, errors))
}

pub fn render(e: &Estate, rows: &[AppCost], errors: &[(String, String)]) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "  {:<18} {:<22} {:>9} {:>8} {:>6} {:>9}\n",
        "app", "size", "machine", "volumes", "ipv4", "per month"
    ));
    for r in rows {
        let machine = if r.always_on {
            format!("${:.2}", r.machines)
        } else {
            "asleep*".to_string()
        };
        s.push_str(&format!(
            "  {:<18} {:<22} {:>9} {:>8} {:>6} {:>9}\n",
            r.app,
            r.size,
            machine,
            format!("${:.2}", r.volumes),
            format!("${:.2}", r.ipv4),
            format!("${:.2}", r.fixed())
        ));
    }
    let fixed: f64 = rows.iter().map(AppCost::fixed).sum();
    let ceiling: f64 = rows.iter().map(|r| r.sleeper_ceiling).sum();
    s.push_str(&format!(
        "\n  Fixed (always-on machines + volumes + IPs): ${fixed:.2}/month\n"
    ));
    s.push_str(&format!(
        "  * Sleeping machines add their awake time: $0 if never woken, up to ${ceiling:.2} if awake all month.\n"
    ));
    s.push_str(&format!(
        "  Prices: {} (checked {}).",
        e.prices.source, e.prices.checked
    ));
    if !e.prices.note.is_empty() {
        s.push_str(&format!(" {}", e.prices.note));
    }
    s.push('\n');
    for (app, err) in errors {
        s.push_str(&format!("  couldn't price {app}: {err}\n"));
    }
    s
}

pub fn to_json(e: &Estate, rows: &[AppCost], errors: &[(String, String)]) -> Value {
    let num = |f: f64| Value::Num((f * 100.0).round() / 100.0);
    Value::Obj(vec![
        (
            "fixed_month".into(),
            num(rows.iter().map(AppCost::fixed).sum()),
        ),
        (
            "sleeper_ceiling_month".into(),
            num(rows.iter().map(|r| r.sleeper_ceiling).sum()),
        ),
        ("prices_source".into(), Value::Str(e.prices.source.clone())),
        (
            "prices_checked".into(),
            Value::Str(e.prices.checked.clone()),
        ),
        (
            "apps".into(),
            Value::Arr(
                rows.iter()
                    .map(|r| {
                        Value::Obj(vec![
                            ("app".into(), Value::Str(r.app.clone())),
                            ("size".into(), Value::Str(r.size.clone())),
                            ("always_on".into(), Value::Bool(r.always_on)),
                            ("fixed_month".into(), num(r.fixed())),
                            ("sleeper_ceiling_month".into(), num(r.sleeper_ceiling)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "errors".into(),
            Value::Arr(
                errors
                    .iter()
                    .map(|(a, e)| Value::Str(format!("{a}: {e}")))
                    .collect(),
            ),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estate;
    use crate::live::{LiveVolume, Machine};

    fn m(autostop: &str, min: u32, cpus: u32, mb: u32) -> Machine {
        Machine {
            id: "m".into(),
            state: "started".into(),
            region: "lhr".into(),
            cpu_kind: "shared".into(),
            cpus,
            memory_mb: mb,
            autostop: autostop.into(),
            min_running: min,
            mounts: vec![],
        }
    }

    #[test]
    fn always_on_vs_asleep() {
        let p = estate::load(estate::SAMPLE).unwrap().prices;
        let on = LiveApp {
            machines: vec![m("off", 1, 2, 2048)],
            volumes: vec![LiveVolume {
                id: "v".into(),
                name: "d".into(),
                size_gb: 3,
            }],
            ..Default::default()
        };
        let c = app_cost(&p, "api", &on);
        assert!(c.always_on);
        assert!((c.fixed() - (13.39 + 0.45)).abs() < 0.02, "{}", c.fixed());

        let asleep = LiveApp {
            machines: vec![m("stop", 0, 1, 512)],
            ..Default::default()
        };
        let c = app_cost(&p, "x", &asleep);
        assert!(!c.always_on);
        assert_eq!(c.fixed(), 0.0);
        assert!((c.sleeper_ceiling - 3.69).abs() < 0.02);

        // autostop on but min 1 still keeps one machine on all month.
        let pinned = LiveApp {
            machines: vec![m("stop", 1, 1, 512)],
            ..Default::default()
        };
        assert!(app_cost(&p, "y", &pinned).always_on);
    }
}
