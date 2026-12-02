//! Device tokens for the LAN dashboard: `aiq remote add|list|remove`.
//!
//! Each device (another PC, a phone) gets its own token, shown once. Only
//! its SHA-256 is kept, in `AIQ_HOME/remotes.cfg` (`name = <hex>` lines).
//! The file is read on every LAN request, so a removed device is locked out
//! at once, with no restart.

use crate::error::{AiqError, Result};
use crate::output::Output;
use serde_json::json;
use std::path::PathBuf;

fn path() -> Result<PathBuf> {
    Ok(crate::home::dir()?.join("remotes.cfg"))
}

/// Device names: 1-32 letters, digits, `.`, `_` or `-`.
fn valid_name(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// The devices as (name, token hash), in file order.
fn load() -> Result<Vec<(String, String)>> {
    let p = path()?;
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let l = raw.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let (k, v) = l.split_once('=').ok_or_else(|| {
            AiqError::config(format!("{}:{}: expected 'name = hash'", p.display(), i + 1))
        })?;
        out.push((k.trim().to_string(), v.trim().to_string()));
    }
    Ok(out)
}

fn save(list: &[(String, String)]) -> Result<()> {
    let mut text =
        String::from("# aiq LAN devices: name = SHA-256 of its token (aiq remote add|remove)\n");
    for (n, h) in list {
        text.push_str(&format!("{n} = {h}\n"));
    }
    let p = path()?;
    let tmp = p.with_extension("cfg.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &p)?;
    Ok(())
}

/// The device a token belongs to, if any.
pub fn authenticate(token: &str) -> Result<Option<String>> {
    let token = token.trim();
    if token.is_empty() {
        return Ok(None);
    }
    let h = crate::sha256::hex(token.as_bytes());
    Ok(load()?.into_iter().find(|(_, x)| *x == h).map(|(n, _)| n))
}

pub fn cmd_remote(sub: &[String]) -> Result<Output> {
    let name = || -> Result<&str> {
        let n = sub
            .get(1)
            .map(String::as_str)
            .ok_or_else(|| AiqError::usage("give the device a name, for example laptop"))?;
        if valid_name(n) {
            Ok(n)
        } else {
            Err(AiqError::usage(format!(
                "device name '{n}' must be 1-32 letters, digits, '.', '_' or '-'"
            )))
        }
    };
    match sub.first().map(String::as_str) {
        Some("add") => {
            let n = name()?;
            let mut list = load()?;
            if list.iter().any(|(x, _)| x == n) {
                return Err(
                    AiqError::new("REFUSED", format!("device '{n}' already has a token"))
                        .next(format!("aiq remote remove {n}   (then add it again)")),
                );
            }
            let token = crate::tls::random_hex(16)?;
            list.push((n.to_string(), crate::sha256::hex(token.as_bytes())));
            save(&list)?;
            Ok(Output::new(
                json!({"device": n, "token": token}),
                format!(
                    "token for '{n}' (shown once; type it on that device's login page):\n{token}"
                ),
            ))
        }
        Some("list") => {
            let list = load()?;
            let text = if list.is_empty() {
                "no devices (add one with: aiq remote add <name>)".to_string()
            } else {
                list.iter()
                    .map(|(n, _)| n.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(Output::new(
                json!({"devices": list.iter().map(|(n, _)| json!({"name": n})).collect::<Vec<_>>()}),
                text,
            ))
        }
        Some("remove") => {
            let n = name()?;
            let mut list = load()?;
            let before = list.len();
            list.retain(|(x, _)| x != n);
            if list.len() == before {
                return Err(
                    AiqError::new("NOT_FOUND", format!("no device '{n}'")).next("aiq remote list")
                );
            }
            save(&list)?;
            Ok(Output::new(
                json!({"removed": n}),
                format!("removed '{n}'; its token no longer opens the dashboard"),
            ))
        }
        _ => Err(AiqError::usage(
            "remote add <name> | remote list | remote remove <name>",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names() {
        assert!(valid_name("laptop"));
        assert!(valid_name("pc-2.home_x"));
        assert!(!valid_name(""));
        assert!(!valid_name("a b"));
        assert!(!valid_name("x=y"));
        assert!(!valid_name(&"a".repeat(33)));
    }
}
