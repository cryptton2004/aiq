//! Path globs for `protected_paths`: `*` matches within one folder name,
//! `**` across folders, `?` one character. A pattern ending in `/` matches
//! everything under that folder.

pub fn matches(pattern: &str, path: &str) -> bool {
    let p = if let Some(dir) = pattern.strip_suffix('/') {
        format!("{dir}/**")
    } else {
        pattern.to_string()
    };
    let fold = |s: &str| {
        if cfg!(windows) {
            s.to_ascii_lowercase()
        } else {
            s.to_string()
        }
    };
    m(fold(&p).as_bytes(), fold(path).as_bytes())
}

fn m(p: &[u8], s: &[u8]) -> bool {
    match p {
        [] => s.is_empty(),
        [b'*', b'*'] => true,
        [b'*', b'*', rest @ ..] => {
            let rest = rest.strip_prefix(b"/").unwrap_or(rest);
            (0..=s.len()).any(|i| (i == 0 || s[i - 1] == b'/') && m(rest, &s[i..])) || m(rest, s)
        }
        [b'*', rest @ ..] => (0..=s.len())
            .take_while(|&i| i == 0 || s[i - 1] != b'/')
            .any(|i| m(rest, &s[i..])),
        [b'?', rest @ ..] => s.first().is_some_and(|c| *c != b'/') && m(rest, &s[1..]),
        [c, rest @ ..] => s.first() == Some(c) && m(rest, &s[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn globs() {
        assert!(matches("tools/aiq/", "tools/aiq/default.cfg"));
        assert!(matches("scripts/**/*.ps1", "scripts/agent/lib/Gate.ps1"));
        assert!(matches("**/*.csproj", "a/b/T.csproj"));
        assert!(matches("**/*.csproj", "T.csproj"));
        assert!(matches("AGENTS.md", "AGENTS.md"));
        assert!(!matches("*.md", "docs/x.md"));
        assert!(matches("src/?.rs", "src/a.rs"));
        assert!(!matches("tools/aiq/", "tools/aiqx/a"));
    }
}
