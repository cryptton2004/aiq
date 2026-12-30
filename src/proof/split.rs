//! How evidence text is cut into its keys. Whitespace, `,` and `;` end a
//! key, except inside the arguments of a `test:` key: one row of a
//! parameterised test (`C.M(1,"a b")`) is one key.

use serde_json::Value;

fn ends(c: char) -> bool {
    c.is_whitespace() || c == ',' || c == ';'
}

/// Where the parenthesis `s` starts with closes, just past it. Quoted text
/// is skipped; it must close on the same line.
fn closes(s: &str) -> Option<usize> {
    let (mut depth, mut quoted, mut escaped) = (0usize, false, false);
    for (i, c) in s.char_indices() {
        if c == '\n' {
            return None;
        }
        if quoted {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = false;
            }
            continue;
        }
        match c {
            '"' => quoted = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// The length of the token `s` starts with. A `test:` key whose
/// parenthesis never closes ends before it.
fn token_len(s: &str) -> usize {
    let test = s.starts_with("test:");
    let mut at = 0;
    while let Some(c) = s[at..].chars().next() {
        if ends(c) {
            break;
        }
        if test && c == '(' && at > "test:".len() {
            match closes(&s[at..]) {
                Some(n) => at += n,
                None => break,
            }
        } else {
            at += c.len_utf8();
        }
    }
    at
}

/// The tokens of one evidence text, in order.
pub fn tokens(evidence: &str) -> impl Iterator<Item = &str> {
    let mut rest = evidence;
    std::iter::from_fn(move || {
        rest = rest.trim_start_matches(ends);
        if rest.is_empty() {
            return None;
        }
        let (token, after) = rest.split_at(token_len(rest));
        rest = after;
        Some(token)
    })
}

/// The values of `<kind>:<value>` keys in one evidence text, in order.
pub fn keys<'a>(evidence: &'a str, kind: &str) -> Vec<&'a str> {
    let p = format!("{kind}:");
    tokens(evidence)
        .filter_map(|t| t.strip_prefix(p.as_str()))
        .filter(|v| !v.is_empty())
        .collect()
}

/// Every `test:` key of the criteria, each once, in order.
pub fn cited_tests(criteria: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in criteria {
        for k in keys(c["evidence"].as_str().unwrap_or(""), "test") {
            if !out.iter().any(|x| x == k) {
                out.push(k.to_string());
            }
        }
    }
    out
}

/// Cited tests as a project's command gets them in `GATE_CITED_TESTS`:
/// separated by spaces, so without a row's arguments, which may hold some.
pub fn cited_env(cited: &[String]) -> String {
    let mut out: Vec<&str> = Vec::new();
    for k in cited.iter().map(|k| method(k)) {
        if !out.contains(&k) {
            out.push(k);
        }
    }
    out.join(" ")
}

/// A test name without a parameterised row's arguments:
/// `C.M(1,"a",Fail)` is `C.M`.
pub fn method(name: &str) -> &str {
    name.split('(').next().unwrap_or(name).trim()
}

/// A parameterised row's arguments, with their parentheses.
pub fn row(name: &str) -> Option<&str> {
    name.find('(').map(|i| name[i..].trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_s_arguments_stay_in_its_key() {
        let k = |e| keys(e, "test");
        assert_eq!(
            k("test:A.Sum(0,False), test:A.Say(\"a) b; c\", 2) commit:abc"),
            ["A.Sum(0,False)", "A.Say(\"a) b; c\", 2)"]
        );
        assert_eq!(k("test:A.F(G(1, 2), 3);test:B"), ["A.F(G(1, 2), 3)", "B"]);
        // One that never closes is its test, and hides no key after it.
        assert_eq!(k("test:A.Sum(0, test:B.C"), ["A.Sum", "B.C"]);
        // Only a test key's own parenthesis counts.
        assert_eq!(k("(test:A test:B (see it, too)"), ["B"]);
        assert_eq!(keys("commit:abc(x, y)", "commit"), ["abc(x"]);
    }

    #[test]
    fn a_command_gets_the_tests_without_arguments() {
        let v = ["A.Sum(1, 2)", "A.Sum(3, 4)", "B.C"].map(String::from);
        assert_eq!(cited_env(&v), "A.Sum B.C");
    }
}
