//! A red the machine caused at a memory peak on this PC: a solo red whose
//! failed tests pass on main ([`crate::gatemem::machine_red`]), or any red,
//! batch too, whose failure names a Windows crash code (a test process
//! killed by a full commit charge) while the samples show a peak. Either is
//! not charged, once per submission (`PEAK_RED`).

use crate::config::Repo;
use crate::diagnose::Diagnosis;
use crate::error::Result;
use crate::gatemem::{PEAK_RED, machine_red, peak_during};
use crate::jobs::Tree;

/// Exit codes of a process that died for lack of memory (decimal as a test
/// runner prints a signed exit code, and hex).
const CRASH: [&str; 6] = [
    "-1073740791",
    "0xc0000409",
    "-1073741819",
    "0xc0000005",
    "-2147024882",
    "0x8007000e",
];

/// The crash code a failure line names, if any.
pub fn crash_code(d: &Diagnosis) -> Option<&'static str> {
    let lines: Vec<String> = d
        .errors
        .iter()
        .chain(d.evidence.iter())
        .map(|l| l.to_lowercase())
        .collect();
    CRASH
        .into_iter()
        .find(|c| lines.iter().any(|l| l.contains(c)))
}

/// Why the red of `t` is the machine's, if it is (see the module).
pub fn machine(
    repo: &Repo,
    t: &Tree,
    failed: &[String],
    d: &Diagnosis,
    floor: f64,
    passing: impl FnOnce() -> Result<Vec<String>>,
) -> Result<Option<String>> {
    let solo = t.members.len() == 1;
    if solo && let Some(w) = machine_red(repo, t.id, t.tip, t.tree, failed, floor, passing)? {
        return Ok(Some(w));
    }
    let Some(code) = crash_code(d) else {
        return Ok(None);
    };
    let Some(peak) = peak_during(&repo.project, t.tree, floor)? else {
        return Ok(None);
    };
    if solo {
        let c = crate::db::open()?;
        let was: serde_json::Value =
            crate::db::kv_get(&c, &repo.project, &crate::redgate::env_key(t.id))?
                .and_then(|v| serde_json::from_str(&v).ok())
                .unwrap_or_default();
        if was["tip"] == t.tip && was["peak"] == true {
            return Ok(None);
        }
    }
    Ok(Some(format!(
        "{PEAK_RED} ({peak}) and a test process crashed ({code}): the machine's, not the \
         change's (once per submission)"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crash_code_is_found_in_any_case() {
        let d = |l: &str| Diagnosis {
            step: None,
            errors: vec![l.to_string()],
            machine: None,
            evidence: Vec::new(),
        };
        assert_eq!(
            crash_code(&d("expected exit 1, got -1073740791")),
            Some("-1073740791")
        );
        assert_eq!(crash_code(&d("exited with 0xC0000005")), Some("0xc0000005"));
        assert_eq!(crash_code(&d("expected exit 1, got 2")), None);
    }
}
