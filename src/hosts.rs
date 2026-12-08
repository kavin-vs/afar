//! Host aliases from ~/.ssh/config. ssh itself resolves everything else (HostName, User, ProxyJump...).

use std::path::{Path, PathBuf};

pub fn load() -> Vec<String> {
    let Some(home) = std::env::home_dir() else { return vec![] };
    let mut out = vec![];
    parse_file(&home.join(".ssh/config"), &home, &mut out, 0);
    let mut seen = std::collections::HashSet::new();
    out.retain(|h| seen.insert(h.clone()));
    out
}

fn parse_file(path: &Path, home: &Path, out: &mut Vec<String>, depth: u8) {
    if depth > 16 {
        return;
    }
    if let Ok(text) = std::fs::read_to_string(path) {
        parse(&text, home, out, depth);
    }
}

fn parse(text: &str, home: &Path, out: &mut Vec<String>, depth: u8) {
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, rest) = line.split_once(|c: char| c.is_whitespace() || c == '=').unwrap_or((line, ""));
        let args = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=');
        match key.to_ascii_lowercase().as_str() {
            "host" => out.extend(
                args.split_whitespace()
                    .filter(|p| !p.contains(['*', '?', '!']))
                    .map(|p| p.trim_matches('"').to_string()),
            ),
            "include" => {
                for pat in args.split_whitespace() {
                    for file in expand_include(pat.trim_matches('"'), home) {
                        parse_file(&file, home, out, depth + 1);
                    }
                }
            }
            _ => {}
        }
    }
}

/// `~/x`, absolute, or relative to ~/.ssh. Wildcards are supported in the file name only.
// ponytail: no wildcards in directory components; use the glob crate if someone needs `conf.d/*/x`.
fn expand_include(pat: &str, home: &Path) -> Vec<PathBuf> {
    let path = if let Some(rest) = pat.strip_prefix("~/") {
        home.join(rest)
    } else if Path::new(pat).is_absolute() {
        PathBuf::from(pat)
    } else {
        home.join(".ssh").join(pat)
    };
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !name.contains(['*', '?']) {
        return vec![path];
    }
    let (Some(dir), name) = (path.parent(), name.to_string()) else { return vec![] };
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|f| wildcard(&name, f)))
        .map(|e| e.path())
        .collect();
    files.sort();
    files
}

fn wildcard(pat: &str, s: &str) -> bool {
    match pat.chars().next() {
        None => s.is_empty(),
        Some('*') => (0..=s.len()).filter(|&i| s.is_char_boundary(i)).any(|i| wildcard(&pat[1..], &s[i..])),
        Some(p) => {
            s.chars().next().is_some_and(|c| p == '?' || p == c) && {
                let n = s.chars().next().unwrap().len_utf8();
                wildcard(&pat[p.len_utf8()..], &s[n..])
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hosts_and_includes() {
        let home = std::env::temp_dir().join(format!("afar-cli-test-{}", std::process::id()));
        std::fs::create_dir_all(home.join(".ssh/conf.d")).unwrap();
        std::fs::write(home.join(".ssh/conf.d/a.conf"), "Host inc1\n").unwrap();
        std::fs::write(home.join(".ssh/conf.d/skip.txt"), "Host nope\n").unwrap();
        std::fs::write(home.join("abs"), "host=inc2\n").unwrap();
        let cfg = format!(
            "# c\nHost web db\n  HostName 1.2.3.4\nHost *\nHost !bad ok? \"q\"\nInclude conf.d/*.conf {}\n",
            home.join("abs").display()
        );
        let mut out = vec![];
        parse(&cfg, &home, &mut out, 0);
        std::fs::remove_dir_all(&home).unwrap();
        assert_eq!(out, ["web", "db", "q", "inc1", "inc2"]);
        assert!(wildcard("*.conf", "a.conf") && !wildcard("*.conf", "a.txt") && wildcard("a?c", "abc"));
    }

    #[test]
    fn wildcard_edges() {
        assert!(wildcard("*", "") && wildcard("*", "anything"));
        assert!(wildcard("a*b*c", "aXXbYc") && !wildcard("a*b*c", "aXXbY"));
        assert!(wildcard("?é", "xé") && !wildcard("?", ""));
        assert!(!wildcard("", "x"));
    }

    #[test]
    fn include_paths_resolve() {
        let home = Path::new("/h");
        assert_eq!(expand_include("~/x", home), [PathBuf::from("/h/x")]);
        assert_eq!(expand_include("x", home), [PathBuf::from("/h/.ssh/x")]);
        #[cfg(unix)] // "/etc" is not absolute on Windows
        assert_eq!(expand_include("/etc/ssh/x", home), [PathBuf::from("/etc/ssh/x")]);
        assert!(expand_include("/does-not-exist/*.conf", home).is_empty());
    }
}
