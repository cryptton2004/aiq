//! `worker_env_drop`: variables of aiq's own environment (a key, a
//! password) that what runs a worker's code never sees. Applied on the PC
//! that starts the process, to what it would inherit; a variable
//! `worker_env` sets by name is given all the same.

use std::process::Command;

/// Names every program or aiq itself needs.
const KEPT: &[&str] = &[
    "PATH",
    "PATHEXT",
    "COMSPEC",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "HOME",
    "HOMEDRIVE",
    "HOMEPATH",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "TEMP",
    "TMP",
];
const OWN: &[&str] = &["AIQ_", "AIT_", "GATE_"];

fn patterns(line: &str) -> impl Iterator<Item = &str> {
    line.split(',').map(str::trim).filter(|p| !p.is_empty())
}

/// Whether `pattern` (a name, or a start and `*`) covers `name`. Case never
/// counts: Windows ignores it.
fn covers(pattern: &str, name: &str) -> bool {
    let (p, n) = (pattern.to_uppercase(), name.to_uppercase());
    match p.strip_suffix('*') {
        Some(start) => n.starts_with(start),
        None => n == p,
    }
}

fn fits(p: &str) -> Result<(), String> {
    let start = p.strip_suffix('*').unwrap_or(p);
    if start.is_empty() || start.contains(['*', '=', ' ']) {
        return Err(format!(
            "worker_env_drop: '{p}' is not a name, or the start of one and *"
        ));
    }
    let up = start.to_uppercase();
    let own = OWN
        .iter()
        .find(|o| up.starts_with(*o) || (p.ends_with('*') && o.starts_with(&up)));
    match own.or_else(|| KEPT.iter().find(|k| covers(p, k))) {
        Some(k) => Err(format!(
            "worker_env_drop: '{p}' would take {k}, which jobs need"
        )),
        None => Ok(()),
    }
}

/// Whether the line may be saved.
pub fn check(line: &str) -> Result<(), String> {
    patterns(line).try_for_each(fits)
}

/// Takes the variables `line` names out of what `c` inherits. A name that
/// does not fit is one Needs-you item; the others still go.
pub fn apply(c: &mut Command, line: &str) {
    let list: Vec<&str> = patterns(line).filter(|p| fits(p).is_ok()).collect();
    if list.is_empty() {
        return;
    }
    for (k, _) in std::env::vars_os() {
        if k.to_str()
            .is_some_and(|n| list.iter().any(|p| covers(p, n)))
        {
            c.env_remove(k);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::check;

    #[test]
    fn what_jobs_need_is_never_dropped() {
        assert!(check("SHOP_KEY, NPM_TOKEN,AWS_*").is_ok());
        assert!(check("").is_ok());
        for bad in [
            "*", "P*", "path", "AIQ_X", "ai*", "gate_*", "TEM*", "A=b", "A*B",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }
}
