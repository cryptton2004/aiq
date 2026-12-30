//! The referee: what decides that a change may land. A gate's result counts
//! only while the referee it was earned under is in force: the gate,
//! evidence check, holdout and recheck commands, and the content of every
//! file outside the repository they name (those inside are in the tree).

use crate::config::{Config, Repo};
use crate::db;
use crate::error::{AiqError, Result};
use crate::sha256::hex;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

const KEYS: [&str; 4] = ["gate", "evidence_check", "holdout", "recheck"];
/// A file above this size is a program: its size and date stand for it.
const PROGRAM: u64 = 1024 * 1024;
/// Before a result an agent PC earned with outside files of its own.
const AGENT: &str = "agent ";
/// The gate's files changed while it ran, last time.
const MOVED: &str = "gate_files_moved";
/// The optional command whose words decide whether a green is reused.
const PRINT: &str = "gate_fingerprint";

/// The referee in force. An error while a file it names cannot be read:
/// nothing is known to match then.
pub fn now(repo: &Repo, cfg: &Config) -> Result<String> {
    of(cfg, &repo.root, &repo.gate_worktree(cfg))
}

fn of(cfg: &Config, root: &Path, gate: &Path) -> Result<String> {
    let mut text = String::new();
    for k in KEYS {
        text.push_str(cfg.values.get(k).map_or("", String::as_str));
        text.push('\0');
        for f in crate::protected::named(cfg, k, root).outside {
            text.push_str(&format!("{f}\0{}\0", content(&gate.join(&f))?));
        }
    }
    Ok(hex(text.as_bytes()))
}

/// Whether a word is no file at all: none there, or no name for one.
fn no_file(k: ErrorKind) -> bool {
    use ErrorKind::{InvalidFilename, InvalidInput, NotADirectory, NotFound};
    matches!(k, NotFound | NotADirectory | InvalidFilename | InvalidInput)
}

fn content(f: &Path) -> Result<String> {
    let unread = |e: std::io::Error| {
        let why = format!("{}, which the gate's commands name: {e}", f.display());
        AiqError::new("IO_ERROR", format!("cannot read {why}")).retryable()
    };
    let m = match std::fs::metadata(f) {
        // Not there is an answer too: a switch, or a file the gate makes.
        Err(e) if no_file(e.kind()) => return Ok("none".into()),
        Err(e) => return Err(unread(e)),
        Ok(m) => m,
    };
    if m.is_dir() {
        return Ok("folder".into());
    }
    if m.len() > PROGRAM {
        let at = m.modified().map_err(unread)?;
        let at = at.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        return Ok(format!("{} {at}", m.len()));
    }
    Ok(hex(&std::fs::read(f).map_err(unread)?))
}

/// The referee a finished run is kept under. Files that changed while it
/// ran leave it unknown which ones it was earned under, so it is gated
/// again, once: a second time in a row the gate writes them itself.
pub fn earned(repo: &Repo, cfg: &Config, before: &str, on_agent: bool) -> Result<String> {
    if on_agent {
        let any = KEYS.iter().any(|k| {
            !crate::protected::named(cfg, k, &repo.root)
                .outside
                .is_empty()
        });
        return Ok(format!("{}{before}", if any { AGENT } else { "" }));
    }
    let after = now(repo, cfg)?;
    let c = db::open()?;
    let moved = db::kv_get(&c, &repo.project, MOVED)?.is_some_and(|v| v == "1");
    let again = after != before && !moved;
    db::kv_set(
        &c,
        &repo.project,
        MOVED,
        if after != before { "1" } else { "0" },
    )?;
    Ok(if again {
        format!("moved {after}")
    } else {
        after
    })
}

/// Whether a result kept under `kept` may be published under `now`.
pub fn stands(kept: &str, now: &str) -> bool {
    kept.strip_prefix(AGENT).unwrap_or(kept) == now
}

/// What `gate_fingerprint` prints (a compiler's version, a database's
/// schema): `None` when it is not set, empty when it did not answer.
pub fn print(repo: &Repo, cfg: &Config) -> Result<Option<String>> {
    let Some(line) = cfg.values.get(PRINT).filter(|l| !l.trim().is_empty()) else {
        return Ok(None);
    };
    let words = crate::proc::split(line)?;
    let c = crate::proc::command(&words, &repo.root)?;
    let scratch = repo.state_dir()?.join("fingerprint");
    let out = crate::proc::output_within(c, Some(Duration::from_secs(30)), &scratch);
    Ok(Some(match out {
        Ok(Some(o)) if o.status.success() && o.stdout.len() <= 4096 => hex(&o.stdout),
        _ => String::new(),
    }))
}

fn print_key(tree: &str) -> String {
    format!("{PRINT}:{tree}")
}

/// Keeps the fingerprint a green of `tree` was earned under.
pub fn keep_print(repo: &Repo, cfg: &Config, tree: &str) -> Result<()> {
    if let Some(p) = print(repo, cfg)? {
        let c = db::open()?;
        db::kv_set(&c, &repo.project, &print_key(tree), &p)?;
    }
    Ok(())
}

/// Whether an earlier green of `tree` may be used again: always without
/// `gate_fingerprint`, else only when it says the same as then.
pub fn same_print(repo: &Repo, cfg: &Config, tree: &str) -> Result<bool> {
    let Some(p) = print(repo, cfg)? else {
        return Ok(true);
    };
    let c = db::open()?;
    let was = db::kv_get(&c, &repo.project, &print_key(tree))?;
    Ok(!p.is_empty() && was == Some(p))
}

/// Why the queued merge `sha` may not be published on the gate it has: the
/// referee changed since. Asks with the config as it is on disk now. A
/// commit with no gate on record is not aiq's to judge.
pub fn changed(repo: &Repo, cfg: &Config, sha: &str) -> Result<Option<String>> {
    let tree = crate::mainred::tree_of(repo, sha)?;
    let Some(kept) = crate::jobs::earned_under(repo, &tree)? else {
        return Ok(None);
    };
    let file = cfg.file.as_ref().map(|f| f.to_string_lossy().to_string());
    let cfg = Config::load(repo, file.as_deref())?;
    Ok((!stands(&kept, &now(repo, &cfg)?)).then(|| {
        "the gate's commands or files changed since this passed; it is gated again".to_string()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gate_result_belongs_to_its_referee() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("referee-{}", std::process::id()));
        let root = dir.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        let r = |text: &str| of(&Config::from_text(text).unwrap(), &root, &root).unwrap();
        let a = r("gate = sh gate.sh\n");
        assert_ne!(a, r("gate = sh gate.sh --quick\n"));
        assert_ne!(a, r("gate = sh gate.sh\nholdout = sh h.sh\n"));
        assert_ne!(a, r("gate = sh gate.sh\nrecheck = sh r.sh\n"));
        assert_eq!(a, r("gate = sh gate.sh\nworkers = 4\n"));
        // A file outside the repository counts by what it holds.
        let cfg = "gate = sh gate.sh\nholdout = sh ../h.sh\n";
        let none = r(cfg);
        std::fs::write(dir.join("h.sh"), "one").unwrap();
        let one = r(cfg);
        std::fs::write(dir.join("h.sh"), "two").unwrap();
        assert!(none != one && one != r(cfg));
        std::fs::write(dir.join("h.sh"), "one").unwrap();
        assert_eq!(one, r(cfg));
        // Words with a slash that are no file on any system.
        r("gate = sh gate.sh /c a:/b*?.txt web:/x\n");
    }

    #[test]
    fn an_agents_green_is_published_but_not_reused() {
        assert!(stands("agent abc", "abc") && stands("abc", "abc"));
        assert!(!stands("moved abc", "abc") && !stands("agent abc", "abd"));
    }
}
