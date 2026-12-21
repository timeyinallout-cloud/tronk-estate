//! The two commands that change things: `apply` (rewrite an app's fly.toml to
//! match estate.toml and open a pull request; merging stays a human step) and
//! `deploy` (backup -> deploy -> health check -> drift check -> stop the Fly agent).

use crate::estate::{self, App, Estate};
use crate::live::{self, run, Source};
use crate::plan;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const USER_AGENT: &str = concat!(
    "tronk-estate/",
    env!("CARGO_PKG_VERSION"),
    " (+",
    env!("CARGO_PKG_REPOSITORY"),
    ")"
);

/// Stops the flyctl background agent when dropped, so every exit path of a
/// command that touched Fly ends with `fly agent stop` (the security audit
/// flags a running agent as critical).
pub struct FlyAgentGuard;
impl Drop for FlyAgentGuard {
    fn drop(&mut self) {
        let _ = Command::new("fly").args(["agent", "stop"]).output();
    }
}

/// RFC 3339 UTC timestamp, second precision, for comparing with GitHub's.
pub fn utc_rfc3339(t: SystemTime) -> String {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Set `key` in `table` (use "vm[0]" for the first [[vm]], "" for the root)
/// to `literal`, keeping indentation and any trailing comment. Inserts the key
/// under the table header if missing; refuses if the table itself is missing.
pub fn set_key(src: &str, table: &str, key: &str, literal: &str) -> Result<String, String> {
    let mut lines: Vec<String> = src.lines().map(str::to_string).collect();
    let mut current = String::new();
    let mut header_at: Option<usize> = if table.is_empty() {
        Some(usize::MAX)
    } else {
        None
    };
    let mut vm_seen = 0;
    let mut hit = None;
    for (i, raw) in lines.iter().enumerate() {
        let t = raw.trim();
        if t.starts_with("[[") {
            let name = t.trim_start_matches("[[").trim_end_matches("]]").trim();
            current = if name == "vm" {
                vm_seen += 1;
                format!("vm[{}]", vm_seen - 1)
            } else {
                format!("{name}[]")
            };
            if current == table {
                header_at = Some(i);
            }
            continue;
        }
        if t.starts_with('[') {
            current = t
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim()
                .to_string();
            if current == table {
                header_at = Some(i);
            }
            continue;
        }
        if current == table {
            if let Some(rest) = t.strip_prefix(key) {
                if rest.trim_start().starts_with('=') {
                    hit = Some(i);
                    break;
                }
            }
        }
    }
    if let Some(i) = hit {
        let raw = &lines[i];
        let indent: String = raw.chars().take_while(|c| c.is_whitespace()).collect();
        // Keep the trailing comment and the spacing before it.
        let comment = crate::toml::find_unquoted(raw, '#')
            .map(|p| {
                let start = raw[..p].trim_end().len();
                raw[start..].to_string()
            })
            .unwrap_or_default();
        lines[i] = format!("{indent}{key} = {literal}{comment}");
    } else {
        match header_at {
            None => return Err(format!("fly.toml has no [{table}] section; add it by hand")),
            Some(usize::MAX) => {
                // Root key: put it after the last root-level line before any table.
                let at = lines
                    .iter()
                    .position(|l| l.trim().starts_with('['))
                    .unwrap_or(lines.len());
                lines.insert(at, format!("{key} = {literal}"));
            }
            Some(h) => {
                let indent: String = lines
                    .get(h + 1)
                    .map(|l| l.chars().take_while(|c| c.is_whitespace()).collect())
                    .unwrap_or_else(|| "  ".into());
                lines.insert(h + 1, format!("{indent}{key} = {literal}"));
            }
        }
    }
    let mut out = lines.join("\n");
    if src.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

/// fly.toml rewritten so its managed settings match the estate. Only the
/// settings that differ are touched; `app` and `[mounts]` are left to a human.
pub fn reconcile_fly_toml(src: &str, a: &App) -> Result<String, String> {
    let cfg = live::parse_fly_toml(src)?;
    let mut s = src.to_string();
    for f in plan::check_config(a, &cfg) {
        s = match f.field.as_str() {
            "primary_region" => set_key(&s, "", "primary_region", &format!("\"{}\"", a.region))?,
            "cpu_kind" => set_key(&s, "vm[0]", "cpu_kind", &format!("\"{}\"", a.cpu_kind))?,
            "cpus" => set_key(&s, "vm[0]", "cpus", &a.cpus.to_string())?,
            "memory_mb" => set_key(&s, "vm[0]", "memory", &format!("\"{}mb\"", a.memory_mb))?,
            "auto_stop_machines" => set_key(
                &s,
                "http_service",
                "auto_stop_machines",
                if a.always_on { "\"off\"" } else { "\"stop\"" },
            )?,
            "min_machines_running" => set_key(
                &s,
                "http_service",
                "min_machines_running",
                if a.always_on { "1" } else { "0" },
            )?,
            other => {
                return Err(format!(
                    "fly.toml `{other}` differs (want {}, have {}); change it by hand",
                    f.want, f.have
                ))
            }
        };
    }
    Ok(s)
}

pub fn line_diff(old: &str, new: &str) -> String {
    let (o, n): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    // Edits only replace or insert lines, so a simple LCS walk is enough.
    let mut dp = vec![vec![0u16; n.len() + 1]; o.len() + 1];
    for i in (0..o.len()).rev() {
        for j in (0..n.len()).rev() {
            dp[i][j] = if o[i] == n[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, String::new());
    while i < o.len() || j < n.len() {
        if i < o.len() && j < n.len() && o[i] == n[j] {
            i += 1;
            j += 1;
        } else if i < o.len() && (j == n.len() || dp[i + 1][j] >= dp[i][j + 1]) {
            out.push_str(&format!("- {}\n", o[i]));
            i += 1;
        } else {
            out.push_str(&format!("+ {}\n", n[j]));
            j += 1;
        }
    }
    out
}

fn cache_dir(app: &str) -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache")
        });
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    base.join("tronk-estate").join(format!("{app}-{stamp}"))
}

fn clone(e: &Estate, a: &App) -> Result<PathBuf, String> {
    let dir = cache_dir(&a.name);
    std::fs::create_dir_all(dir.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
    let repo = format!("{}/{}", e.owner, a.repo);
    run(
        "gh",
        &[
            "repo",
            "clone",
            &repo,
            &dir.to_string_lossy(),
            "--",
            "-q",
            "--depth",
            "1",
        ],
    )?;
    Ok(dir)
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut full = vec!["-C", dir.to_str().ok_or("non-UTF-8 path")?];
    full.extend(args);
    run("git", &full)
}

pub fn apply(e: &Estate, src: &dyn Source, app: &str, open_pr: bool) -> Result<String, String> {
    let a = e.app(app)?;
    let old = src.fly_toml(&e.owner, &a.repo)?;
    let new = reconcile_fly_toml(&old, a)?;
    if new == old {
        return Ok(format!(
            "{app}: fly.toml already matches estate.toml; nothing to apply.\n"
        ));
    }
    let diff = line_diff(&old, &new);
    if !open_pr {
        return Ok(format!(
            "{app}: fly.toml would change:\n{diff}\nRe-run with --pr to open a pull request (merging and deploying stay separate steps).\n"
        ));
    }
    let dir = clone(e, a)?;
    let branch_ts = utc_rfc3339(SystemTime::now())
        .replace([':', '-'], "")
        .replace('T', "-");
    let branch = format!("estate/{app}-{}", &branch_ts[..13]);
    let file = dir.join("fly.toml");
    let on_disk = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
    if on_disk != old {
        return Err("fly.toml changed on GitHub while we were reading it; re-run".into());
    }
    std::fs::write(&file, &new).map_err(|e| e.to_string())?;
    git(&dir, &["checkout", "-q", "-b", &branch])?;
    git(&dir, &["add", "fly.toml"])?;
    let msg = format!(
        "Match fly.toml to estate.toml\n\ntronk-estate apply {app}: the managed settings (region, size,\nauto-stop, min machines) now match the declared estate.\n"
    );
    git(&dir, &["commit", "-q", "-m", &msg])?;
    git(&dir, &["push", "-q", "-u", "origin", &branch])?;
    let base = git(&dir, &["rev-parse", "--abbrev-ref", "origin/HEAD"])
        .unwrap_or_else(|_| "origin/main".into());
    let base = base.trim().trim_start_matches("origin/").to_string();
    let body = format!(
        "`tronk-estate apply {app}` brings fly.toml in line with estate.toml.\n\n```diff\n{diff}```\n\nNothing changes on Fly until this is merged and `tronk-estate deploy {app} --yes` runs.\n"
    );
    let url = run(
        "gh",
        &[
            "api",
            &format!("repos/{}/{}/pulls", e.owner, a.repo),
            "-X",
            "POST",
            "-f",
            &format!("title=Match fly.toml to estate.toml ({app})"),
            "-f",
            &format!("head={branch}"),
            "-f",
            &format!("base={base}"),
            "-f",
            &format!("body={body}"),
            "--jq",
            ".html_url",
        ],
    )?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(format!("{app}: opened {}\n{diff}", url.trim()))
}

fn health_ok(url: &str, within: Duration) -> Result<(), String> {
    let start = Instant::now();
    let mut last = String::new();
    while start.elapsed() < within {
        let code = Command::new("curl")
            .args([
                "-sS",
                "-o",
                "/dev/null",
                "-w",
                "%{http_code}",
                "--max-time",
                "20",
                "-A",
                USER_AGENT,
                url,
            ])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        if code == "200" {
            return Ok(());
        }
        last = code;
        std::thread::sleep(Duration::from_secs(5));
    }
    Err(format!(
        "{url} did not return 200 within {}s (last: {last})",
        within.as_secs()
    ))
}

fn backup(e: &Estate, a: &App, l: &live::LiveApp, log: &mut dyn FnMut(&str)) -> Result<(), String> {
    let repo = format!("{}/{}", e.owner, a.repo);
    if let Some(wf) = &a.backup_workflow {
        let since = utc_rfc3339(SystemTime::now() - Duration::from_secs(5));
        run("gh", &["workflow", "run", wf, "-R", &repo])?;
        log(&format!("backup: started {wf}"));
        let start = Instant::now();
        let id = loop {
            let out = run(
                "gh",
                &[
                    "run",
                    "list",
                    "-R",
                    &repo,
                    "-w",
                    wf,
                    "-L",
                    "5",
                    "--json",
                    "databaseId,createdAt",
                    "--jq",
                    &format!("[.[]|select(.createdAt >= \"{since}\")][0].databaseId // empty"),
                ],
            )?;
            if !out.trim().is_empty() {
                break out.trim().to_string();
            }
            if start.elapsed() > Duration::from_secs(120) {
                return Err(format!("backup run for {wf} never appeared"));
            }
            std::thread::sleep(Duration::from_secs(5));
        };
        run("gh", &["run", "watch", &id, "-R", &repo, "--exit-status"])
            .map_err(|e| format!("backup run {id} failed, deploy aborted: {e}"))?;
        log(&format!("backup: run {id} succeeded"));
    }
    // Every attached volume also gets a Fly snapshot (cheap: first 10 GB free).
    for v in &l.volumes {
        let result = run(
            "fly",
            &["volumes", "snapshots", "create", &v.id, "-a", &a.name],
        );
        log(&snapshot_outcome(&v.name, &v.id, result)?);
    }
    Ok(())
}

/// A brand-new app's volume has never been attached to a machine, and Fly
/// refuses to snapshot it ("uninitialized volume"). It holds no data yet, so
/// there is nothing to lose: that case is reported and the deploy goes on.
/// Every other snapshot failure still stops the deploy.
pub fn snapshot_outcome(
    name: &str,
    id: &str,
    result: Result<String, String>,
) -> Result<String, String> {
    match result {
        Ok(_) => Ok(format!("backup: snapshot requested for {name} ({id})")),
        Err(e) if e.contains("uninitialized volume") => Ok(format!(
            "backup: {name} ({id}) has never been attached, so it holds no data yet; no snapshot needed"
        )),
        Err(e) => Err(e),
    }
}

/// Fetches each build secret's value. Values are returned, never logged; an
/// empty or missing value is an error, so a deploy can't silently build
/// without its secret. `env` and `gh` are injected for tests.
pub fn resolve_build_secrets(
    list: &[estate::BuildSecret],
    env: &dyn Fn(&str) -> Option<String>,
    gh: &dyn Fn() -> Result<String, String>,
) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for b in list {
        let value = match &b.source {
            estate::SecretSource::Gh => {
                gh().map_err(|e| format!("build secret {}: `gh auth token` failed: {e}", b.id))?
            }
            estate::SecretSource::Env(var) => env(var).ok_or_else(|| {
                format!(
                    "build secret {}: environment variable {var} is not set",
                    b.id
                )
            })?,
        };
        let value = value.trim().to_string();
        if value.is_empty() {
            return Err(format!(
                "build secret {}: its source gave an empty value",
                b.id
            ));
        }
        out.push((b.id.clone(), value));
    }
    Ok(out)
}

fn gh_auth_token() -> Result<String, String> {
    let out = Command::new("gh")
        .args(["auth", "token"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    String::from_utf8(out.stdout).map_err(|e| e.to_string())
}

pub fn deploy(
    e: &Estate,
    src: &dyn Source,
    app: &str,
    yes: bool,
    log: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let a = e.app(app)?;
    let steps = format!(
        "deploy {app}: 1) check fly.toml on GitHub matches estate.toml  2) backup ({}{})  3) fly deploy --remote-only from a fresh clone of {}/{}  4) wait for {} to return 200  5) re-check live drift  6) fly agent stop",
        a.backup_workflow.as_deref().map(|w| format!("{w} + ")).unwrap_or_default(),
        "volume snapshots",
        e.owner,
        a.repo,
        a.health
    );
    let steps = if a.build_secrets.is_empty() {
        steps
    } else {
        let names: Vec<&str> = a.build_secrets.iter().map(|b| b.id.as_str()).collect();
        format!("{steps}  (build secrets: {})", names.join(", "))
    };
    if !yes {
        log(&steps);
        log("dry run: add --yes to do it.");
        return Ok(());
    }
    let _agent = FlyAgentGuard;
    let dir = clone(e, a)?;
    let toml = std::fs::read_to_string(dir.join("fly.toml")).map_err(|e| e.to_string())?;
    let cfg_drift = plan::check_config(a, &live::parse_fly_toml(&toml)?);
    if !cfg_drift.is_empty() {
        let list: Vec<String> = cfg_drift
            .iter()
            .map(|f| format!("{} (want {}, have {})", f.field, f.want, f.have))
            .collect();
        return Err(format!(
            "fly.toml on GitHub doesn't match estate.toml: {}. Run `tronk-estate apply {app} --pr` and merge first.",
            list.join("; ")
        ));
    }
    let head = git(&dir, &["log", "-1", "--format=%h %s"])?;
    log(&format!("deploying {} ({})", a.repo, head.trim()));
    // Before the backup: a missing token should stop the deploy while nothing
    // has changed yet.
    let secrets =
        resolve_build_secrets(&a.build_secrets, &|v| std::env::var(v).ok(), &gh_auth_token)?;
    let before = live::read_app(src, app)?;
    backup(e, a, &before, log)?;
    let mut args: Vec<String> = ["deploy", "--remote-only", "--ha=false", "-a", app]
        .iter()
        .map(|s| s.to_string())
        .collect();
    for (id, value) in &secrets {
        // flyctl takes the value on its command line; on a shared machine
        // other users' `ps` could see it for the length of the build.
        args.push("--build-secret".into());
        args.push(format!("{id}={value}"));
    }
    if !secrets.is_empty() {
        let names: Vec<&str> = secrets.iter().map(|(id, _)| id.as_str()).collect();
        log(&format!("build secrets: {}", names.join(", ")));
    }
    let status = Command::new("fly")
        // --ha=false: one machine per app (estate `machines`, SQLite apps); on a
        // first deploy Fly would otherwise create two.
        .args(&args)
        .current_dir(&dir)
        .status()
        .map_err(|e| format!("could not run fly deploy: {e}"))?;
    if !status.success() {
        return Err(format!(
            "fly deploy failed ({status}); the backup above is your restore point"
        ));
    }
    health_ok(&a.health, Duration::from_secs(150))?;
    log(&format!("health: {} returned 200", a.health));
    let after = live::read_app(src, app)?;
    let drift = plan::check_live(a, &after);
    if drift.is_empty() {
        log("live: in step with estate.toml");
    } else {
        for f in drift {
            log(&format!(
                "live drift: {}: want {}, have {}",
                f.field, f.want, f.have
            ));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn snapshot_of_a_never_attached_volume_is_not_an_error() {
        let fly = Err("`fly volumes snapshots create vol_1 -a x` failed: Error: \
                       unable to perform backup against uninitialized volume"
            .to_string());
        let msg = super::snapshot_outcome("data", "vol_1", fly).unwrap();
        assert!(msg.contains("never been attached"));
        assert!(super::snapshot_outcome("data", "vol_1", Ok(String::new()))
            .unwrap()
            .contains("snapshot requested"));
        let other = Err("`fly ...` failed: Error: unauthorized".to_string());
        assert!(super::snapshot_outcome("data", "vol_1", other).is_err());
    }

    use super::*;
    use crate::estate;

    const FLY: &str = "app = \"web\"\nprimary_region = \"lhr\"\n\n[http_service]\n  internal_port = 8000\n  # why\n  auto_stop_machines = \"off\"  # keep\n  min_machines_running = 1\n\n  [[http_service.checks]]\n    path = \"/health\"\n\n[[vm]]\n  cpus = 1\n  memory = \"512mb\"\n";

    #[test]
    fn timestamps() {
        assert_eq!(utc_rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(
            utc_rfc3339(UNIX_EPOCH + Duration::from_secs(1_797_437_578)),
            "2026-12-16T16:12:58Z"
        );
        assert_eq!(
            utc_rfc3339(UNIX_EPOCH + Duration::from_secs(951_782_400)),
            "2000-02-29T00:00:00Z"
        );
    }

    #[test]
    fn set_key_keeps_comments_and_scopes_tables() {
        let s = set_key(FLY, "http_service", "auto_stop_machines", "\"stop\"").unwrap();
        assert!(
            s.contains("  auto_stop_machines = \"stop\"  # keep\n"),
            "{s}"
        );
        // [[http_service.checks]] is a different table: path untouched.
        let s = set_key(&s, "vm[0]", "cpu_kind", "\"shared\"").unwrap();
        assert!(
            s.contains("[[vm]]\n  cpu_kind = \"shared\"\n  cpus = 1"),
            "{s}"
        );
        assert!(set_key(FLY, "mounts", "source", "\"x\"").is_err());
    }

    #[test]
    fn reconcile_is_minimal_and_idempotent() {
        let mut a = estate::load(estate::SAMPLE)
            .unwrap()
            .app("web")
            .unwrap()
            .clone();
        a.volumes.clear();
        // An app already in step is left byte-for-byte alone.
        assert_eq!(reconcile_fly_toml(FLY, &a).unwrap(), FLY);

        a.always_on = false;
        a.memory_mb = 1024;
        let new = reconcile_fly_toml(FLY, &a).unwrap();
        assert_eq!(reconcile_fly_toml(&new, &a).unwrap(), new, "idempotent");
        assert!(plan::check_config(&a, &live::parse_fly_toml(&new).unwrap()).is_empty());
        let d = line_diff(FLY, &new);
        assert!(
            d.contains("-   auto_stop_machines = \"off\"  # keep\n"),
            "{d}"
        );
        assert!(
            d.contains("+   auto_stop_machines = \"stop\"  # keep\n"),
            "{d}"
        );
        assert!(d.contains("+   min_machines_running = 0"), "{d}");
        assert!(d.contains("+   memory = \"1024mb\""), "{d}");
        assert!(
            !d.contains("cpu_kind"),
            "unset cpu_kind already means shared: {d}"
        );
    }

    #[test]
    fn build_secrets_resolve_or_refuse() {
        use crate::estate::{BuildSecret, SecretSource};
        let list = vec![
            BuildSecret {
                id: "gh_token".into(),
                source: SecretSource::Gh,
            },
            BuildSecret {
                id: "npm".into(),
                source: SecretSource::Env("NPM_TOKEN".into()),
            },
        ];
        let env = |v: &str| (v == "NPM_TOKEN").then(|| "n-value\n".to_string());
        let gh = || Ok("g-value\n".to_string());
        assert_eq!(
            resolve_build_secrets(&list, &env, &gh).unwrap(),
            vec![
                ("gh_token".to_string(), "g-value".to_string()),
                ("npm".to_string(), "n-value".to_string())
            ]
        );
        let no_env = |_: &str| None;
        let err = resolve_build_secrets(&list, &no_env, &gh).unwrap_err();
        assert!(err.contains("NPM_TOKEN is not set"), "{err}");
        let empty_gh = || Ok("  \n".to_string());
        assert!(resolve_build_secrets(&list, &env, &empty_gh)
            .unwrap_err()
            .contains("empty value"));
        let bad_gh = || Err("not logged in".to_string());
        assert!(resolve_build_secrets(&list, &env, &bad_gh)
            .unwrap_err()
            .contains("not logged in"));
        // Errors name the secret, never a value.
        assert!(!err.contains("value"));
        assert!(resolve_build_secrets(&[], &no_env, &bad_gh)
            .unwrap()
            .is_empty());
    }
}
