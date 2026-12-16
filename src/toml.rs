//! The TOML subset that estate.toml and our fly.toml files use: comments,
//! `[table]` and `[[array.of.tables]]` headers, bare or quoted keys, strings,
//! integers, floats, booleans and (multi-line) arrays. Anything else is an
//! error with a line number, never a silent guess. Single-line inline tables
//! are kept as raw text, because fly.toml may carry them in sections we don't read.

#[derive(Debug, Clone, PartialEq)]
pub enum TVal {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Arr(Vec<TVal>),
    Raw(String),
}

impl TVal {
    pub fn str(&self) -> Option<&str> {
        match self {
            TVal::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn int(&self) -> Option<i64> {
        match self {
            TVal::Int(n) => Some(*n),
            _ => None,
        }
    }
    pub fn float(&self) -> Option<f64> {
        match self {
            TVal::Float(f) => Some(*f),
            TVal::Int(n) => Some(*n as f64),
            _ => None,
        }
    }
    pub fn bool(&self) -> Option<bool> {
        match self {
            TVal::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn strs(&self) -> Option<Vec<String>> {
        match self {
            TVal::Arr(a) => a.iter().map(|v| v.str().map(str::to_string)).collect(),
            _ => None,
        }
    }
}

/// A parsed document: tables in file order. The root table is "". Array
/// tables are named `name[0]`, `name[1]`, ...
#[derive(Debug, Default)]
pub struct Doc {
    pub tables: Vec<(String, Vec<(String, TVal)>)>,
}

impl Doc {
    pub fn table(&self, name: &str) -> Option<&[(String, TVal)]> {
        self.tables
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, kv)| kv.as_slice())
    }
    pub fn get(&self, table: &str, key: &str) -> Option<&TVal> {
        self.table(table)?
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }
    /// Names of the direct child tables of `prefix` (e.g. "app" -> ["shop", ...]).
    pub fn children(&self, prefix: &str) -> Vec<String> {
        let p = format!("{prefix}.");
        let mut out: Vec<String> = Vec::new();
        for (n, _) in &self.tables {
            if let Some(rest) = n.strip_prefix(&p) {
                let first = split_key_path(rest).into_iter().next().unwrap_or_default();
                if !first.is_empty() && !out.contains(&first) {
                    out.push(first);
                }
            }
        }
        out
    }
}

/// Split `a."b.c".d` into ["a", "b.c", "d"].
fn split_key_path(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in s.chars() {
        match c {
            '"' => quoted = !quoted,
            '.' if !quoted => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out.into_iter().map(|p| p.trim().to_string()).collect()
}

/// Join path parts, quoting any that contain a dot so they round-trip.
pub fn join_path(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|p| {
            if p.contains('.') {
                format!("\"{p}\"")
            } else {
                p.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

pub fn parse(src: &str) -> Result<Doc, String> {
    let mut doc = Doc {
        tables: vec![(String::new(), Vec::new())],
    };
    let mut counts: Vec<(String, usize)> = Vec::new();
    let lines: Vec<&str> = src.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let lineno = i + 1;
        let line = strip_comment(lines[i]).trim().to_string();
        i += 1;
        if line.is_empty() {
            continue;
        }
        if let Some(inner) = line.strip_prefix("[[").and_then(|l| l.strip_suffix("]]")) {
            let name = canon(inner.trim(), lineno)?;
            let n = match counts.iter_mut().find(|(k, _)| *k == name) {
                Some((_, c)) => {
                    *c += 1;
                    *c - 1
                }
                None => {
                    counts.push((name.clone(), 1));
                    0
                }
            };
            doc.tables.push((format!("{name}[{n}]"), Vec::new()));
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let name = canon(inner.trim(), lineno)?;
            if doc.table(&name).is_some() {
                return Err(format!("line {lineno}: table [{name}] defined twice"));
            }
            doc.tables.push((name, Vec::new()));
            continue;
        }
        let Some(eq) = find_unquoted(&line, '=') else {
            return Err(format!("line {lineno}: expected `key = value`"));
        };
        let key = parse_key(line[..eq].trim(), lineno)?;
        let mut rhs = line[eq + 1..].trim().to_string();
        // Multi-line arrays: keep reading until the brackets balance.
        while rhs.starts_with('[') && !brackets_balanced(&rhs) {
            if i >= lines.len() {
                return Err(format!("line {lineno}: unterminated array"));
            }
            rhs.push(' ');
            rhs.push_str(strip_comment(lines[i]).trim());
            i += 1;
        }
        let (v, rest) = parse_value(&rhs, lineno)?;
        if !rest.trim().is_empty() {
            return Err(format!(
                "line {lineno}: unexpected text after value: {}",
                rest.trim()
            ));
        }
        let table = &mut doc.tables.last_mut().expect("root table").1;
        if table.iter().any(|(k, _)| *k == key) {
            return Err(format!("line {lineno}: key `{key}` set twice"));
        }
        table.push((key, v));
    }
    Ok(doc)
}

fn canon(path: &str, lineno: usize) -> Result<String, String> {
    let parts = split_key_path(path);
    if parts.iter().any(|p| p.is_empty()) {
        return Err(format!("line {lineno}: bad table name [{path}]"));
    }
    Ok(join_path(
        &parts.iter().map(String::as_str).collect::<Vec<_>>(),
    ))
}

fn parse_key(k: &str, lineno: usize) -> Result<String, String> {
    if let Some(q) = k.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return Ok(q.to_string());
    }
    if !k.is_empty()
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Ok(k.to_string());
    }
    Err(format!(
        "line {lineno}: unsupported key `{k}` (dotted keys are not supported)"
    ))
}

fn strip_comment(line: &str) -> &str {
    match find_unquoted(line, '#') {
        Some(i) => &line[..i],
        None => line,
    }
}

/// Index of `target` outside any '...' or "..." string.
pub(crate) fn find_unquoted(s: &str, target: char) -> Option<usize> {
    let mut in_basic = false;
    let mut in_lit = false;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if in_basic {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_basic = false;
            }
            continue;
        }
        if in_lit {
            if c == '\'' {
                in_lit = false;
            }
            continue;
        }
        match c {
            '"' => in_basic = true,
            '\'' => in_lit = true,
            c if c == target => return Some(i),
            _ => {}
        }
    }
    None
}

fn brackets_balanced(s: &str) -> bool {
    let mut depth = 0i32;
    let mut in_basic = false;
    let mut in_lit = false;
    let mut escaped = false;
    for c in s.chars() {
        if in_basic {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_basic = false;
            }
            continue;
        }
        if in_lit {
            if c == '\'' {
                in_lit = false;
            }
            continue;
        }
        match c {
            '"' => in_basic = true,
            '\'' => in_lit = true,
            '[' => depth += 1,
            ']' => depth -= 1,
            _ => {}
        }
    }
    depth <= 0
}

fn parse_value(s: &str, lineno: usize) -> Result<(TVal, &str), String> {
    let s = s.trim_start();
    let bad = |what: &str| Err(format!("line {lineno}: {what}"));
    if s.starts_with("\"\"\"") || s.starts_with("'''") {
        return bad("multi-line strings are not supported");
    }
    if let Some(rest) = s.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => return Ok((TVal::Str(out), &rest[i + 1..])),
                '\\' => match chars.next().map(|(_, c)| c) {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    other => return bad(&format!("unsupported escape \\{}", other.unwrap_or(' '))),
                },
                c => out.push(c),
            }
        }
        return bad("unterminated string");
    }
    if let Some(rest) = s.strip_prefix('\'') {
        return match rest.find('\'') {
            Some(end) => Ok((TVal::Str(rest[..end].to_string()), &rest[end + 1..])),
            None => bad("unterminated string"),
        };
    }
    if let Some(mut rest) = s.strip_prefix('[') {
        let mut items = Vec::new();
        loop {
            rest = rest.trim_start();
            if let Some(r) = rest.strip_prefix(']') {
                return Ok((TVal::Arr(items), r));
            }
            let (v, r) = parse_value(rest, lineno)?;
            items.push(v);
            rest = r.trim_start();
            if let Some(r) = rest.strip_prefix(',') {
                rest = r;
            } else if !rest.starts_with(']') {
                return bad("expected ',' or ']' in array");
            }
        }
    }
    if s.starts_with('{') {
        // Inline table: keep it raw (single line only). Nothing we read uses one.
        return match s.find('}') {
            Some(end) => Ok((TVal::Raw(s[..=end].to_string()), &s[end + 1..])),
            None => bad("unterminated inline table"),
        };
    }
    let end = s
        .find(|c: char| c == ',' || c == ']' || c.is_whitespace())
        .unwrap_or(s.len());
    let tok = &s[..end];
    let rest = &s[end..];
    match tok {
        "true" => return Ok((TVal::Bool(true), rest)),
        "false" => return Ok((TVal::Bool(false), rest)),
        _ => {}
    }
    let clean = tok.replace('_', "");
    if let Ok(n) = clean.parse::<i64>() {
        return Ok((TVal::Int(n), rest));
    }
    if clean.contains(['.', 'e', 'E']) {
        if let Ok(f) = clean.parse::<f64>() {
            return Ok((TVal::Float(f), rest));
        }
    }
    bad(&format!("unsupported value `{tok}`"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLY: &str = r#"
# comment
app = "shop"   # trailing
primary_region = "lhr"

[http_service]
  internal_port = 8000
  auto_stop_machines = "off"
  min_machines_running = 1

  [[http_service.checks]]
    interval = "15s"
    path = "/health"

[[vm]]
  cpus = 1
  memory = "512mb"
"#;

    #[test]
    fn reads_fly_toml() {
        let d = parse(FLY).unwrap();
        assert_eq!(d.get("", "app").and_then(TVal::str), Some("shop"));
        assert_eq!(
            d.get("http_service", "min_machines_running")
                .and_then(TVal::int),
            Some(1)
        );
        assert_eq!(
            d.get("http_service.checks[0]", "path").and_then(TVal::str),
            Some("/health")
        );
        assert_eq!(d.get("vm[0]", "memory").and_then(TVal::str), Some("512mb"));
    }

    #[test]
    fn arrays_quoted_tables_children() {
        let d = parse(
            "[app.worker]\nsecrets = [\n  \"A\", # one\n  \"B\",\n]\n[dns.\"example.com\"]\nx = 1.5\n[app.shop]\ny = 'lit # not a comment'\n",
        )
        .unwrap();
        assert_eq!(d.children("app"), vec!["worker", "shop"]);
        assert_eq!(
            d.get("app.worker", "secrets").and_then(TVal::strs),
            Some(vec!["A".into(), "B".into()])
        );
        assert_eq!(d.children("dns"), vec!["example.com"]);
        assert_eq!(
            d.get("dns.\"example.com\"", "x").and_then(TVal::float),
            Some(1.5)
        );
        assert_eq!(
            d.get("app.shop", "y").and_then(TVal::str),
            Some("lit # not a comment")
        );
    }

    #[test]
    fn errors_name_the_line() {
        let e = parse("a = 1\na = 2\n").unwrap_err();
        assert!(e.starts_with("line 2"), "{e}");
        assert!(parse("a.b = 1").unwrap_err().contains("dotted"));
        assert!(parse("x = [1, 2").unwrap_err().contains("unterminated"));
        assert!(parse("[t]\n[t]\n").unwrap_err().contains("twice"));
        assert!(parse("x = nope").is_err());
    }
}
